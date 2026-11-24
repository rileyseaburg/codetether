use codetether_api::{
    forgejo::issue_plan::{Client, Error},
    http,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
const REPO: &str = r#"{"full_name":"owner/repo","clone_url":"https://forgejo.example/owner/repo.git","default_branch":"main"}"#;
const ISSUE: &str = r#"{"number":9,"state":"open","title":"Fix this","body":"Requirements"}"#;
fn server(responses: Vec<(String, u16, String)>) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(
        listener.local_addr().unwrap(),
        "owner/repo",
        "https://forgejo.example/owner/repo.git",
        "synthetic",
    )
    .unwrap();
    let worker = thread::spawn(move || {
        for (path, status, body) in responses {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(request.target, path);
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic".as_slice())
            );
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, worker)
}
fn response(path: &str, status: u16, body: &str) -> (String, u16, String) {
    (
        format!("/api/v1/repos/owner/repo{path}"),
        status,
        body.into(),
    )
}
#[test]
fn issues_pin_default_commit_or_reuse_the_existing_issue_branch() {
    for exists in [false, true] {
        let branch = if exists { "codetether/issue-9" } else { "main" };
        let snapshot = format!(
            r#"{{"name":"{branch}","commit":{{"id":"{}"}}}}"#,
            "a".repeat(40)
        );
        let mut responses = vec![response("", 200, REPO), response("/issues/9", 200, ISSUE)];
        if exists {
            responses.push(response("/branches/codetether%2Fissue-9", 200, &snapshot));
        } else {
            responses.push(response("/branches/codetether%2Fissue-9", 404, "{}"));
            responses.push(response("/branches/main", 200, &snapshot));
        }
        let (client, server) = server(responses);
        let mut checks = 0;
        let plan = client
            .resolve(9, false, || {
                checks += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(plan.checkout_branch, branch);
        assert_eq!(plan.work_branch, "codetether/issue-9");
        assert_eq!(plan.head_sha, "a".repeat(40));
        assert_eq!(plan.description, "Requirements");
        assert_eq!(plan.pull_request, 0);
        assert_eq!(checks, if exists { 6 } else { 8 });
        server.join().unwrap();
    }
}
#[test]
fn pull_requests_pin_their_head_and_reject_unapproved_forks() {
    for fork in [false, true] {
        let name = if fork { "someone/fork" } else { "owner/repo" };
        let pr = format!(
            r#"{{"number":9,"state":"open","merged":false,"head":{{"ref":"fix/bug","sha":"{}","repo":{{"full_name":"{name}"}}}},"base":{{"ref":"release","repo":{{"full_name":"owner/repo"}}}}}}"#,
            "b".repeat(40)
        );
        let (client, server) = server(vec![
            response("", 200, REPO),
            response("/issues/9", 200, ISSUE),
            response("/pulls/9", 200, &pr),
        ]);
        let result = client.resolve(9, true, || Ok(()));
        if fork {
            assert_eq!(result, Err(Error::Fork));
        } else {
            let plan = result.unwrap();
            assert_eq!(plan.base_branch, "release");
            assert_eq!(plan.checkout_branch, "fix/bug");
            assert_eq!(plan.head_sha, "b".repeat(40));
        }
        server.join().unwrap();
    }
}
#[test]
fn mismatched_repository_closed_issue_and_denied_access_stop_reading() {
    let (client, server) = server(vec![response(
        "",
        200,
        &REPO.replace("forgejo.example", "other.example"),
    )]);
    assert_eq!(client.resolve(9, false, || Ok(())), Err(Error::Forbidden));
    server.join().unwrap();
    let (client, server) = self::server(vec![
        response("", 200, REPO),
        response("/issues/9", 200, &ISSUE.replace("open", "closed")),
    ]);
    assert_eq!(client.resolve(9, false, || Ok(())), Err(Error::Closed));
    server.join().unwrap();
    let client = Client::new(
        "127.0.0.1:1".parse().unwrap(),
        "owner/repo",
        "https://forgejo.example/owner/repo.git",
        "synthetic",
    )
    .unwrap();
    assert_eq!(
        client.resolve(9, false, || Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
    assert_eq!(client.resolve(0, false, || panic!()), Err(Error::Invalid));
    assert!(
        Client::new(
            "127.0.0.1:1".parse().unwrap(),
            "owner/repo",
            "https://user:password@forgejo.example/owner/repo.git",
            "synthetic"
        )
        .is_err()
    );
}

#[test]
fn mismatched_snapshot_identity_and_non_commit_heads_are_rejected() {
    let (client, worker) = server(vec![
        response("", 200, REPO),
        response("/issues/9", 200, &ISSUE.replace(":9", ":10")),
    ]);
    assert_eq!(client.resolve(9, false, || Ok(())), Err(Error::Invalid));
    worker.join().unwrap();
    for body in [
        r#"{"name":"codetether/issue-9","commit":{"id":"HEAD"}}"#,
        r#"{"name":"other","commit":{"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}"#,
    ] {
        let (client, worker) = server(vec![
            response("", 200, REPO),
            response("/issues/9", 200, ISSUE),
            response("/branches/codetether%2Fissue-9", 200, body),
        ]);
        assert_eq!(client.resolve(9, false, || Ok(())), Err(Error::Invalid));
        worker.join().unwrap();
    }
}
