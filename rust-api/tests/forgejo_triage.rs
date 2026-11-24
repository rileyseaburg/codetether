use codetether_api::{
    forgejo::triage::{self, Client, Decision, Error},
    http,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
#[test]
fn verdicts_use_last_recognized_line_and_reject_invalid_targets() {
    for (text, expected) in [
        ("no verdict", Decision::Proceed),
        (
            "work\nCODETETHER_TRIAGE: duplicate #6878",
            Decision::Duplicate { number: 6878 },
        ),
        (
            " CODETETHER_triage: NOT_NEEDED benign log",
            Decision::NotNeeded {
                reason: "benign log".into(),
            },
        ),
        ("CODETETHER_TRIAGE: duplicate", Decision::Proceed),
        ("CODETETHER_TRIAGE: duplicate #0", Decision::Proceed),
        (
            "CODETETHER_TRIAGE: duplicate #18446744073709551616 #5",
            Decision::Proceed,
        ),
        (
            "CODETETHER_TRIAGE: duplicate #1\nCODETETHER_TRIAGE: proceed",
            Decision::Proceed,
        ),
        ("inline CODETETHER_TRIAGE: duplicate #2", Decision::Proceed),
        ("CODETETHER_TRIAGE: duplicate_other #2", Decision::Proceed),
    ] {
        assert_eq!(triage::parse(text).unwrap(), expected, "{text}");
    }
    let text = format!("CODETETHER_TRIAGE: not_needed {}", "é".repeat(400));
    let Decision::NotNeeded { reason } = triage::parse(&text).unwrap() else {
        panic!()
    };
    assert_eq!(reason.chars().count(), 300);
    assert_eq!(
        triage::parse(&"x".repeat(1024 * 1024 + 1)),
        Err(Error::Limit)
    );
}
#[test]
fn discovery_ranks_open_work_and_preserves_prompt_contract() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "owner/repo", "synthetic").unwrap();
    let server = thread::spawn(move || {
        for (path, body) in [
            (
                "pulls?state=open&limit=50&page=1",
                r#"[{"number":7,"title":"Fix #6: transport retrying privately attempt","head":{"ref":"codetether/issue-6"}},{"number":5,"title":"unrelated geocoding change"}]"#,
            ),
            (
                "issues?state=open&type=issues&limit=50&page=1",
                r#"[{"number":9,"title":"transport retrying privately attempt 1"},{"number":10,"title":"transport retrying privately attempt 2"},{"number":12,"title":"transport"}]"#,
            ),
        ] {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(request.target, format!("/api/v1/repos/owner/repo/{path}"));
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic".as_slice())
            );
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut checks = 0;
    let candidates = client
        .similar(9, "transport retrying privately attempt 1", || {
            checks += 1;
            Ok(())
        })
        .unwrap();
    server.join().unwrap();
    assert_eq!(checks, 2);
    assert_eq!(
        candidates.iter().map(|c| c.number).collect::<Vec<_>>(),
        vec![7, 10, 12]
    );
    let prompt = triage::instructions(9, &candidates).unwrap();
    assert!(prompt.contains("PR #7 (branch `codetether/issue-6`)"));
    assert!(prompt.contains("CODETETHER_TRIAGE: duplicate #<number>"));
    assert!(prompt.contains("CODETETHER_TRIAGE: not_needed <one-line reason>"));
    assert!(
        triage::instructions(9, &[])
            .unwrap()
            .contains("no similar open")
    );
}
#[test]
fn failed_or_malformed_discovery_never_looks_like_an_empty_success() {
    for (status, body, expected) in [
        (503, "[]", Error::Unavailable),
        (200, "{}", Error::Invalid),
        (200, r#"[{"number":0,"title":"test"}]"#, Error::Invalid),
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
                "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        assert_eq!(client.similar(9, "test", || Ok(())), Err(expected));
        server.join().unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "owner/repo", "synthetic").unwrap();
    assert_eq!(
        client.similar(9, "test", || Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
    assert!(listener.accept().is_err());
}
