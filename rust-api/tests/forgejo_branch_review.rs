use codetether_api::{
    forgejo::{client::Client, publisher::Error},
    http,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
fn serve(replies: Vec<(&'static str, &'static str)>) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(
        listener.local_addr().unwrap(),
        "synthetic",
        "owner/repo",
        42,
    )
    .unwrap();
    let worker = thread::spawn(move || {
        for (path, body) in replies {
            let deadline = Instant::now() + Duration::from_secs(5);
            let socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline);
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(request.target, path);
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, worker)
}
const PAGE1: &str = "/api/v1/repos/owner/repo/pulls?state=open&limit=50&page=1";
const PAGE2: &str = "/api/v1/repos/owner/repo/pulls?state=open&limit=50&page=2";
const MATCH: &str =
    r#"[{"number":7,"head":{"ref":"codetether/issue-9","repo":{"full_name":"owner/repo"}}}]"#;
const PR: &str = r#"{"number":7,"state":"open","merged":false,"head":{"ref":"codetether/issue-9","sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","repo":{"full_name":"owner/repo"}},"title":"Implementation","body":"","html_url":"https://forgejo.example/owner/repo/pulls/7"}"#;
#[test]
fn scans_short_pages_then_refreshes_selected_branch() {
    let (client, server) = serve(vec![
        (PAGE1, MATCH),
        (PAGE2, "[]"),
        ("/api/v1/repos/owner/repo/pulls/7", PR),
    ]);
    let mut checks = 0;
    let pr = client
        .find_open_pull_request("codetether/issue-9", || {
            checks += 1;
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert_eq!(checks, 3);
    assert_eq!(pr.number, 7);
    assert_eq!(pr.head_sha, "a".repeat(40));
    server.join().unwrap();
}
#[test]
fn missing_and_fork_branches_are_not_review_targets() {
    let (client, server) = serve(vec![
        (
            PAGE1,
            r#"[{"number":7,"head":{"ref":"codetether/issue-9","repo":{"full_name":"fork/repo"}}}]"#,
        ),
        (PAGE2, "[]"),
    ]);
    assert!(
        client
            .find_open_pull_request("codetether/issue-9", || Ok(()))
            .unwrap()
            .is_none()
    );
    server.join().unwrap();
}
#[test]
fn unstable_or_ambiguous_discovery_never_picks_an_arbitrary_pr() {
    for replies in [
        vec![(PAGE1, MATCH), (PAGE2, MATCH)],
        vec![(
            PAGE1,
            r#"[{"number":7,"head":{"ref":"codetether/issue-9","repo":{"full_name":"owner/repo"}}},{"number":8,"head":{"ref":"codetether/issue-9","repo":{"full_name":"owner/repo"}}}]"#,
        )],
        vec![
            (PAGE1, MATCH),
            (PAGE2, "[]"),
            (
                "/api/v1/repos/owner/repo/pulls/7",
                r#"{"number":7,"head":{"ref":"other","repo":{"full_name":"owner/repo"}}}"#,
            ),
        ],
    ] {
        let (client, server) = serve(replies);
        assert!(matches!(
            client.find_open_pull_request("codetether/issue-9", || Ok(())),
            Err(Error::Unavailable)
        ));
        server.join().unwrap();
    }
}
#[test]
fn invalid_and_denied_lookup_do_not_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(
        listener.local_addr().unwrap(),
        "synthetic",
        "owner/repo",
        42,
    )
    .unwrap();
    assert!(matches!(
        client.find_open_pull_request("bad\nbranch", || Ok(())),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        client.find_open_pull_request("valid", || Err(Error::Unavailable)),
        Err(Error::Unavailable)
    ));
    assert!(listener.accept().is_err());
}
