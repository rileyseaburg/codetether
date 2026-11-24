use codetether_api::{
    forgejo::{client::Client, finalization::Finalization, publisher::Error, workflow::Status},
    http,
    json::{self, Value},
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
    let client = Client::new(
        listener.local_addr().unwrap(),
        "synthetic",
        "owner/repo",
        42,
    )
    .unwrap();
    let server = thread::spawn(move || {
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
        assert_eq!(request.method, method);
        assert_eq!(request.target, "/api/v1/repos/owner/repo/agent/tasks/42");
        if method == "PATCH" {
            let Value::Object(fields) =
                json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
            else {
                panic!()
            };
            assert_eq!(fields.len(), 2);
            assert_eq!(fields["status"], Value::String("completed".into()));
            assert_eq!(fields["external_task_id"], Value::String("code-1".into()));
        }
        write!(
            reader.get_mut(),
            "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    (client, server)
}
#[test]
fn observes_exact_projection_without_mutation() {
    let intent = Finalization::new("code-1", Status::Completed).unwrap();
    for (status, body, expected) in [
        (
            200,
            r#"{"id":42,"status":"completed","external_task_id":"code-1"}"#,
            Ok(true),
        ),
        (
            200,
            r#"{"id":42,"status":"running","external_task_id":"code-1"}"#,
            Ok(false),
        ),
        (
            200,
            r#"{"id":42,"status":"completed","external_task_id":"other"}"#,
            Ok(false),
        ),
        (
            200,
            r#"{"id":43,"status":"completed","external_task_id":"code-1"}"#,
            Err(Error::Unavailable),
        ),
        (503, "{}", Err(Error::Unavailable)),
    ] {
        let (client, server) = fixture("GET", status, body);
        assert_eq!(client.observe_finalization(&intent, || Ok(())), expected);
        server.join().unwrap();
    }
}
#[test]
fn patch_requires_exact_task_and_status_and_preserves_other_fields() {
    let intent = Finalization::new("code-1", Status::Completed).unwrap();
    for (status, body, expected) in [
        (
            200,
            r#"{"id":42,"status":"completed","external_task_id":"code-1"}"#,
            Ok(()),
        ),
        (
            200,
            r#"{"id":42,"status":"failed","external_task_id":"code-1"}"#,
            Err(Error::OutcomeUnknown),
        ),
        (
            200,
            r#"{"id":42,"status":"completed","external_task_id":"other"}"#,
            Err(Error::OutcomeUnknown),
        ),
        (200, "{}", Err(Error::OutcomeUnknown)),
        (503, "{}", Err(Error::OutcomeUnknown)),
    ] {
        let (client, server) = fixture("PATCH", status, body);
        assert_eq!(client.finalize_workflow(&intent, || Ok(())), expected);
        server.join().unwrap();
    }
}
#[test]
fn no_session_or_stage_is_required_and_denied_calls_do_not_connect() {
    for status in [Status::Completed, Status::Failed, Status::Cancelled] {
        assert!(Finalization::new("", status).is_ok());
    }
    assert!(Finalization::new("bad\nvalue", Status::Failed).is_err());
    assert!(Finalization::new(&"x".repeat(2049), Status::Failed).is_err());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(
        listener.local_addr().unwrap(),
        "synthetic",
        "owner/repo",
        42,
    )
    .unwrap();
    let intent = Finalization::new("", Status::Cancelled).unwrap();
    assert_eq!(
        client.observe_finalization(&intent, || Err(Error::Unavailable)),
        Err(Error::Unavailable)
    );
    assert_eq!(
        client.finalize_workflow(&intent, || Err(Error::Unavailable)),
        Err(Error::Unavailable)
    );
    assert!(listener.accept().is_err());
}
