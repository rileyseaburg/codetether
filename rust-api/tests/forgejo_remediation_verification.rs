use codetether_api::{
    forgejo::{
        remediation::Request,
        remediation_provenance::Key,
        remediation_verification::{self, Error},
    },
    http::{self, client::LocalClient},
    json::{self, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
const AGENT: &str = "ctforgejo_9e1fbe45a595b21bd9146db4a011cae0de38f193";
fn request() -> Request {
    let Value::Object(mut row)=json::parse(r#"{"repository":"owner/repo","pull_request_number":7,"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","prompt":"Fix","target_agent_name":"placeholder","resume_session_id":"author-session","context_id":"forgejo_pr_7_4b7ac3b8dcf3e10797ad","author_provenance_id":"ctprov_1234567890abcdef","forgejo_author_login":"author","git_signer":"forgejo:author","blocking_findings":1,"nonblocking_findings":0,"finding_ids":["chunk-1-finding-1"]}"#).unwrap() else {panic!()};
    row.insert("target_agent_name".into(), Value::String(AGENT.into()));
    Request::parse(row).unwrap()
}
fn key() -> Key<'static> {
    Key {
        id: "author-key",
        secret: b"test-provenance-secret",
        tenant: "tenant",
        agent: AGENT,
    }
}
fn pr() -> String {
    r#"{"number":7,"state":"open","merged":false,"head":{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},"user":{"login":"author"}}"#.into()
}
fn commit() -> String {
    let message = format!(
        "Commit message\n\nCodeTether-Provenance-ID: ctprov_1234567890abcdef\nCodeTether-Session-ID: author-session\nCodeTether-Tenant-ID: tenant\nCodeTether-Agent-Identity: {AGENT}\nCodeTether-Agent-Name: author\nCodeTether-Origin: worker\nCodeTether-Key-ID: author-key\nCodeTether-Signature: 72bc4744ef5ec3461ed0279c9a0d716d12b87d29e711dd8f6263cfe7149005be\n"
    );
    format!(
        r#"{{"sha":"{}","commit":{{"message":{},"verification":{{"verified":true,"signer":{{"username":"author"}}}}}}}}"#,
        "a".repeat(40),
        json::encode(&Value::String(message))
    )
}
fn serve(replies: Vec<(u16, String)>) -> (LocalClient, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(3))
        .unwrap()
        .with_token("synthetic")
        .unwrap();
    let server = std::thread::spawn(move || {
        for (i, (status, body)) in replies.into_iter().enumerate() {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic".as_slice())
            );
            assert_eq!(
                request.target,
                if i == 1 {
                    format!(
                        "/api/v1/repos/owner/repo/git/commits/{}?stat=false&files=false&verification=true",
                        "a".repeat(40)
                    )
                } else {
                    "/api/v1/repos/owner/repo/pulls/7".into()
                }
            );
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, server)
}
#[test]
fn verifies_current_head_signer_and_existing_provenance_protocol() {
    let (client, server) = serve(vec![(200, pr()), (200, commit()), (200, pr())]);
    let mut checks = 0;
    let proof = remediation_verification::verify(
        &client,
        "owner/repo",
        "tenant",
        &request(),
        &key(),
        || {
            checks += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(checks, 6);
    let Value::Object(receipt) = proof.receipt() else {
        panic!()
    };
    assert_eq!(receipt["request"], request().to_value());
    assert_eq!(
        receipt["gateway"],
        Value::String(client.address().to_string())
    );
    assert!(!json::encode(proof.receipt()).contains("test-provenance-secret"));
    server.join().unwrap();
}
#[test]
fn rejects_head_author_signer_and_provenance_mismatches() {
    let wrong_head = pr().replace(&"a".repeat(40), &"b".repeat(40));
    for (replies, error) in [
        (vec![(200, wrong_head.clone())], Error::Conflict),
        (vec![(200, pr().replace("open", "closed"))], Error::Conflict),
        (vec![(200, pr().replace("false", "true"))], Error::Conflict),
        (
            vec![(200, pr().replace("author", "other"))],
            Error::Conflict,
        ),
        (
            vec![(200, pr()), (200, commit().replace("true", "false"))],
            Error::Conflict,
        ),
        (
            vec![
                (200, pr()),
                (
                    200,
                    commit().replace("\"username\":\"author\"", "\"username\":\"other\""),
                ),
            ],
            Error::Conflict,
        ),
        (
            vec![
                (200, pr()),
                (200, commit().replace(&"a".repeat(40), &"b".repeat(40))),
            ],
            Error::Conflict,
        ),
        (
            vec![(200, pr()), (200, commit().replace("72bc4744", "00bc4744"))],
            Error::Provenance,
        ),
        (
            vec![(200, pr()), (200, commit()), (200, wrong_head)],
            Error::Conflict,
        ),
        (vec![(200, "{}".into())], Error::Conflict),
        (vec![(503, "{}".into())], Error::Unavailable),
    ] {
        let (client, server) = serve(replies);
        assert_eq!(
            remediation_verification::verify(
                &client,
                "owner/repo",
                "tenant",
                &request(),
                &key(),
                || Ok(())
            )
            .unwrap_err(),
            error
        );
        server.join().unwrap();
    }
}
#[test]
fn refuses_wrong_destination_and_checks_authorization_before_and_after_reads() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(3)).unwrap();
    let Value::Object(mut changed) = request().to_value() else {
        panic!()
    };
    changed.insert(
        "context_id".into(),
        Value::String("other-conversation".into()),
    );
    assert_eq!(
        remediation_verification::verify(
            &client,
            "owner/repo",
            "tenant",
            &Request::parse(changed).unwrap(),
            &key(),
            || panic!("unbound conversation reached authorization")
        )
        .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        remediation_verification::verify(
            &client,
            "other/repo",
            "tenant",
            &request(),
            &key(),
            || panic!()
        )
        .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        remediation_verification::verify(
            &client,
            "owner/repo",
            "tenant",
            &request(),
            &key(),
            || Err(Error::Forbidden)
        )
        .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let (client, server) = serve(vec![(200, pr())]);
    let mut calls = 0;
    assert_eq!(
        remediation_verification::verify(
            &client,
            "owner/repo",
            "tenant",
            &request(),
            &key(),
            || {
                calls += 1;
                if calls == 2 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            }
        )
        .unwrap_err(),
        Error::Forbidden
    );
    server.join().unwrap();
}
