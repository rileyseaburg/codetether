use codetether_api::{
    forgejo::{client::Client, issue_closure::State, publisher::Error},
    http,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};

fn fixture(
    method: &'static str,
    status: u16,
    body: &'static str,
) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "org/repo", 7).unwrap();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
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
        assert_eq!(request.method, method);
        assert_eq!(request.target, "/api/v1/repos/org/repo/issues/9");
        assert_eq!(
            request.header_values("authorization").next(),
            Some(b"token synthetic".as_slice())
        );
        if method == "PATCH" {
            assert_eq!(request.body, br#"{"state":"closed"}"#);
        }
        write!(
            reader.get_mut(),
            "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    (client, handle)
}
#[test]
fn observes_exact_issue_and_distinguishes_missing_from_failure() {
    for (status, body, expected) in [
        (200, r#"{"number":9,"state":"open"}"#, Ok(State::Open)),
        (200, r#"{"number":9,"state":"closed"}"#, Ok(State::Closed)),
        (404, "{}", Ok(State::Missing)),
        (403, "{}", Err(Error::Unavailable)),
        (503, "{}", Err(Error::Unavailable)),
        (
            200,
            r#"{"number":8,"state":"open"}"#,
            Err(Error::Unavailable),
        ),
        (
            200,
            r#"{"number":9,"state":"unknown"}"#,
            Err(Error::Unavailable),
        ),
    ] {
        let (client, server) = fixture("GET", status, body);
        assert_eq!(client.observe_issue(9, || Ok(())), expected);
        server.join().unwrap();
    }
}
#[test]
fn closure_requires_exact_receipt_and_never_retries_uncertain_write() {
    for (status, body, expected) in [
        (200, r#"{"number":9,"state":"closed"}"#, Ok(())),
        (503, "{}", Err(Error::OutcomeUnknown)),
        (200, "{}", Err(Error::OutcomeUnknown)),
        (
            200,
            r#"{"number":8,"state":"closed"}"#,
            Err(Error::OutcomeUnknown),
        ),
        (
            200,
            r#"{"number":9,"state":"open"}"#,
            Err(Error::OutcomeUnknown),
        ),
    ] {
        let (client, server) = fixture("PATCH", status, body);
        assert_eq!(client.close_issue(9, || Ok(())), expected);
        server.join().unwrap();
    }
}
#[test]
fn invalid_or_unauthorized_requests_do_not_use_transport() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "org/repo", 7).unwrap();
    for issue in [0, u64::MAX] {
        assert_eq!(client.observe_issue(issue, || Ok(())), Err(Error::Invalid));
        assert_eq!(client.close_issue(issue, || Ok(())), Err(Error::Invalid));
    }
    assert_eq!(
        client.observe_issue(9, || Err(Error::Unavailable)),
        Err(Error::Unavailable)
    );
    assert_eq!(
        client.close_issue(9, || Err(Error::Unavailable)),
        Err(Error::Unavailable)
    );
    assert!(listener.accept().is_err());
}
