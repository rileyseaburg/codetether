use codetether_api::{
    http,
    json::{self, Value},
    temporal::{Client, ControlAction, ControlSignal, Error, TerminalSignal},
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

#[test]
fn controls_use_pinned_execution_and_the_existing_workflow_contract() {
    for (action, expected) in [
        (ControlAction::Cancel, "eyJhY3Rpb24iOiJjYW5jZWwiLCJmb3JnZWpvX3Rhc2tfaWQiOjcsInJlcXVlc3RlZF9ieSI6InJpbGV5IiwicmVxdWVzdF9pZCI6InN0YWJsZS1pZCJ9"),
        (ControlAction::Retry, "eyJhY3Rpb24iOiJyZXRyeSIsImZvcmdlam9fdGFza19pZCI6NywicmVxdWVzdGVkX2J5IjoicmlsZXkiLCJyZXF1ZXN0X2lkIjoic3RhYmxlLWlkIn0="),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(listener.local_addr().unwrap(), "default", "synthetic").unwrap();
        let server = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "POST");
            assert_eq!(request.target,
                "/api/v1/namespaces/default/workflows/forgejo-agent-task-7/signal/control");
            let Value::Object(body) = json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap() else { panic!() };
            assert_eq!(body["request_id"], Value::String("stable-id".into()));
            assert_eq!(body["signal_name"], Value::String("control".into()));
            let Value::Object(execution) = &body["workflow_execution"] else { panic!() };
            assert_eq!(execution["workflow_id"], Value::String("forgejo-agent-task-7".into()));
            assert_eq!(execution["run_id"], Value::String("pinned-run".into()));
            let Value::Object(input) = &body["input"] else { panic!() };
            let Value::Array(payloads) = &input["payloads"] else { panic!() };
            let Value::Object(payload) = &payloads[0] else { panic!() };
            assert_eq!(payload["data"], Value::String(expected.into()));
            write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{{}}").unwrap();
        });
        let mut calls = 0;
        client.signal_control_run(7, "pinned-run", "stable-id",
            &ControlSignal { action, requested_by: "riley" }, || { calls += 1; Ok(()) }).unwrap();
        assert_eq!(calls, 1);
        server.join().unwrap();
    }
}

#[test]
fn controls_reject_invalid_targets_and_denied_authority_before_io() {
    let client = Client::new("127.0.0.1:1".parse().unwrap(), "default", "synthetic").unwrap();
    let control = ControlSignal {
        action: ControlAction::Retry,
        requested_by: "riley",
    };
    for (task, run, id) in [
        (0, "run", "id"),
        (u64::MAX, "run", "id"),
        (7, "", "id"),
        (7, "../run", "id"),
        (7, "run", ""),
        (7, "run", "../id"),
    ] {
        assert_eq!(
            client.signal_control_run(task, run, id, &control, || panic!()),
            Err(Error::Invalid)
        );
    }
    for requested_by in ["riley\nadmin".to_owned(), "x".repeat(1025)] {
        let invalid = ControlSignal {
            action: ControlAction::Cancel,
            requested_by: &requested_by,
        };
        assert_eq!(
            client.signal_control_run(7, "run", "id", &invalid, || panic!()),
            Err(Error::Invalid)
        );
    }
    assert_eq!(
        client.signal_control_run(7, "run", "id", &control, || Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
}
