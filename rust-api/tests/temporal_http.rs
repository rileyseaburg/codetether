use codetether_api::{
    http,
    json::{self, Value},
    temporal::{Client, Error, TerminalSignal},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
fn signal() -> TerminalSignal<'static> {
    TerminalSignal {
        task_id: "task-1",
        stage: "review",
        status: "completed",
        session_id: "session-1",
        verdict: "",
        head_sha: "abc",
        pull_request_number: 9,
        review_owner: false,
    }
}
#[test]
fn sends_existing_python_signal_as_a_temporal_json_payload() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "default", "synthetic-token").unwrap();
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        let request = http::read_request(&mut reader).unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.target,
            "/api/v1/namespaces/default/workflows/forgejo-agent-task-7/signal/task_terminal"
        );
        assert_eq!(
            request.header_values("authorization").next(),
            Some(b"Bearer synthetic-token".as_slice())
        );
        let Value::Object(body) = json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            body["request_id"],
            Value::String("durable-request-1".into())
        );
        assert_eq!(body["signal_name"], Value::String("task_terminal".into()));
        assert_eq!(body["namespace"], Value::String("default".into()));
        let Value::Object(input) = &body["input"] else {
            panic!()
        };
        let Value::Array(payloads) = &input["payloads"] else {
            panic!()
        };
        assert_eq!(payloads.len(), 1);
        let Value::Object(payload) = &payloads[0] else {
            panic!()
        };
        let Value::Object(metadata) = &payload["metadata"] else {
            panic!()
        };
        assert_eq!(
            metadata["encoding"],
            Value::String("anNvbi9wbGFpbg==".into())
        );
        assert_eq!(payload["data"],Value::String("eyJ0YXNrX2lkIjoidGFzay0xIiwic3RhZ2UiOiJyZXZpZXciLCJzdGF0dXMiOiJjb21wbGV0ZWQiLCJzZXNzaW9uX2lkIjoic2Vzc2lvbi0xIiwidmVyZGljdCI6IiIsImhlYWRfc2hhIjoiYWJjIiwicHVsbF9yZXF1ZXN0X251bWJlciI6OSwicmV2aWV3X293bmVyIjpmYWxzZX0=".into()));
        write!(
            reader.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{{}}"
        )
        .unwrap();
    });
    let mut authorized = false;
    client
        .signal_terminal(7, "durable-request-1", &signal(), || {
            authorized = true;
            Ok(())
        })
        .unwrap();
    assert!(authorized);
    server.join().unwrap();
}
#[test]
fn invalid_and_denied_signals_never_connect() {
    let client = Client::new("127.0.0.1:1".parse().unwrap(), "default", "synthetic").unwrap();
    assert_eq!(
        client.signal_terminal(7, "id", &signal(), || Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
    let mut invalid = signal();
    invalid.stage = "arbitrary";
    assert_eq!(
        client.signal_terminal(7, "id", &invalid, || panic!()),
        Err(Error::Invalid)
    );
    invalid = signal();
    invalid.status = "running";
    assert_eq!(
        client.signal_terminal(7, "id", &invalid, || panic!()),
        Err(Error::Invalid)
    );
    invalid = signal();
    invalid.verdict = "null";
    assert_eq!(
        client.signal_terminal(7, "id", &invalid, || panic!()),
        Err(Error::Invalid)
    );
    assert_eq!(
        client.signal_terminal(0, "id", &signal(), || panic!()),
        Err(Error::Invalid)
    );
    assert_eq!(
        client.signal_terminal(7, "../../other", &signal(), || panic!()),
        Err(Error::Invalid)
    );
    assert!(Client::new("192.0.2.1:7233".parse().unwrap(), "default", "synthetic").is_err());
}
#[test]
fn uncertain_responses_are_not_retried_or_reported_as_acceptance() {
    for (status, body, expected) in [
        (200, "{\"link\":{}}", Ok(())),
        (200, "{\"error\":\"failed\"}", Err(Error::OutcomeUnknown)),
        (200, "[]", Err(Error::OutcomeUnknown)),
        (200, "", Err(Error::OutcomeUnknown)),
        (404, "{}", Err(Error::OutcomeUnknown)),
        (503, "{}", Err(Error::OutcomeUnknown)),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(listener.local_addr().unwrap(), "default", "synthetic").unwrap();
        let server = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket);
            http::read_request(&mut reader).unwrap();
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        assert_eq!(
            client.signal_terminal(7, "stable-id", &signal(), || Ok(())),
            expected
        );
        server.join().unwrap();
    }
}
