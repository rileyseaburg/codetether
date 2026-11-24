use codetether_api::{
    forgejo::task_creation::{Client, Create, Error, Operation},
    http,
    json::{self, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
fn request() -> Create<'static> {
    Create {
        operation: Operation::Fix,
        prompt: "Fix the issue",
        idempotency_key: "persisted-key",
        issue: 7,
        pull_request: 0,
        head_sha: "",
        actor: "human",
        comment: 9,
    }
}
#[test]
fn creation_reuses_first_party_contract_and_persisted_key_after_uncertainty() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "owner/repo", "synthetic").unwrap();
    let server = thread::spawn(move || {
        let mut previous = None;
        for status in [503, 201] {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.target, "/api/v1/repos/owner/repo/agent/tasks");
            assert_eq!(request.method, "POST");
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic".as_slice())
            );
            let Value::Object(body) =
                json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
            else {
                panic!()
            };
            assert_eq!(
                body["idempotency_key"],
                Value::String("persisted-key".into())
            );
            assert_eq!(body["issue_index"], 7_u64.into());
            assert_eq!(body["operation"], Value::String("fix".into()));
            let Value::Object(metadata) = &body["metadata"] else {
                panic!()
            };
            assert_eq!(metadata.len(), 3);
            assert_eq!(metadata["comment_id"], 9_u64.into());
            if let Some(old) = &previous {
                assert_eq!(&request.body, old);
            } else {
                previous = Some(request.body);
            }
            let reply =
                r#"{"id":42,"html_url":"https://forgejo.example/owner/repo/agent/tasks/42"}"#;
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    assert_eq!(
        client.create(&request(), || Ok(())),
        Err(Error::OutcomeUnknown)
    );
    assert_eq!(client.create(&request(), || Ok(())).unwrap().id, 42);
    server.join().unwrap();
}
#[test]
fn invalid_or_unauthorized_creation_never_connects() {
    let client = Client::new("127.0.0.1:1".parse().unwrap(), "owner/repo", "synthetic").unwrap();
    assert_eq!(
        client.create(&request(), || Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
    let mut bad = request();
    bad.issue = 0;
    assert_eq!(client.create(&bad, || panic!()), Err(Error::Invalid));
    bad = request();
    bad.head_sha = "injected";
    assert_eq!(client.create(&bad, || panic!()), Err(Error::Invalid));
    bad = request();
    bad.idempotency_key = "";
    assert_eq!(client.create(&bad, || panic!()), Err(Error::Invalid));
    assert!(Client::new("192.0.2.1:80".parse().unwrap(), "owner/repo", "synthetic").is_err());
    assert!(Client::new("127.0.0.1:1".parse().unwrap(), "owner/../repo", "synthetic").is_err());
}
#[test]
fn malformed_receipts_are_not_success() {
    for body in [
        "{}",
        "[]",
        r#"{"id":0,"html_url":"https://example.test/"}"#,
        r#"{"id":42,"html_url":"javascript:alert(1)"}"#,
        r#"{"id":42,"html_url":"https://example.test/","id":43}"#,
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            Client::new(listener.local_addr().unwrap(), "owner/repo", "synthetic").unwrap();
        let server = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket);
            http::read_request(&mut reader).unwrap();
            write!(
                reader.get_mut(),
                "HTTP/1.1 201 Created\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        assert_eq!(
            client.create(&request(), || Ok(())),
            Err(Error::OutcomeUnknown)
        );
        server.join().unwrap();
    }
}
