use codetether_api::{
    forgejo::{
        client::Client,
        events,
        publisher::{self, Error, Transport},
    },
    http,
    json::{self, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
};
fn event() -> events::Event {
    let Value::Object(row) =
        json::parse(r#"{"id":"message","content":"hello","password":"hidden"}"#).unwrap()
    else {
        panic!()
    };
    events::normalize("task", &[row]).unwrap().remove(0)
}
#[test]
fn real_http_uses_token_auth_and_encoded_repository_and_checks_receipts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::new(
        listener.local_addr().unwrap(),
        "synthetic-token",
        "owner/repo name",
        7,
    )
    .unwrap();
    let server = thread::spawn(move || {
        for (method, body) in [
            ("GET", r#"{"events":[]}"#),
            ("POST", r#"{"id":9,"sequence":1}"#),
        ] {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, method);
            assert_eq!(
                request.target,
                "/api/v1/repos/owner/repo%20name/agent/tasks/7/events"
            );
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic-token".as_slice())
            );
            if method == "POST" {
                let text = String::from_utf8(request.body).unwrap();
                assert!(!text.contains("hidden"));
                assert!(text.contains("[REDACTED]"));
                assert!(text.contains("ct-v1:"));
            }
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    assert_eq!(publisher::publish(&mut client, &[event()]), Ok(1));
    server.join().unwrap();
}
fn response(body: &str, status: u16, append: bool) -> Result<(), Error> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::new(
        listener.local_addr().unwrap(),
        "synthetic-token",
        "owner/repo",
        7,
    )
    .unwrap();
    let body = body.to_owned();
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
    let result = if append {
        client.append(1, &event())
    } else {
        client.list().map(|_| ())
    };
    server.join().unwrap();
    result
}
#[test]
fn partial_lists_redirects_and_ambiguous_receipts_are_rejected() {
    for body in [
        r#"{"events":[],"has_more":true}"#,
        r#"{"events":[],"total_count":3}"#,
        r#"{"events":[],"next":"page2"}"#,
        r#"{"events":[{"external_id":"x","sequence":0}]}"#,
        "[]",
    ] {
        assert_eq!(response(body, 200, false), Err(Error::Unavailable));
    }
    assert_eq!(response("{}", 302, false), Err(Error::Unavailable));
    for body in [
        "{}",
        r#"{"id":1,"sequence":2}"#,
        r#"{"id":1,"sequence":1,"external_id":"wrong"}"#,
    ] {
        assert_eq!(response(body, 200, true), Err(Error::OutcomeUnknown));
    }
    assert_eq!(response("{}", 503, true), Err(Error::OutcomeUnknown));
}
#[test]
fn rejects_untrusted_destinations_and_invalid_credentials() {
    let loopback = "127.0.0.1:1".parse().unwrap();
    assert!(Client::new("192.0.2.1:80".parse().unwrap(), "token", "owner/repo", 1).is_err());
    assert!(Client::new(loopback, "bad\r\nInjected: yes", "owner/repo", 1).is_err());
    for repo in ["owner", "/repo", "owner/", "owner/repo/extra", "owner/.."] {
        assert!(Client::new(loopback, "token", repo, 1).is_err());
    }
    assert!(Client::new(loopback, "token", "owner/repo", 0).is_err());
}

#[test]
fn session_links_preserve_status_and_workflow_updates_are_explicit() {
    use codetether_api::forgejo::lifecycle::State;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::new(
        listener.local_addr().unwrap(),
        "synthetic-token",
        "owner/repo",
        7,
    )
    .unwrap();
    let server = thread::spawn(move || {
        for workflow in [false, true] {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "PATCH");
            assert_eq!(request.target, "/api/v1/repos/owner/repo/agent/tasks/7");
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic-token".as_slice())
            );
            let Value::Object(payload) =
                json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
            else {
                panic!()
            };
            if workflow {
                assert_eq!(payload["status"], Value::String("failed".into()));
                assert_eq!(payload["error"], Value::String("execution failed".into()));
            } else {
                assert!(!payload.contains_key("status"));
                assert!(!payload.contains_key("result"));
                assert!(!payload.contains_key("error"));
            }
            let status = if workflow { "failed" } else { "cancelled" };
            let body = format!(
                r#"{{"id":7,"external_task_id":"task","external_session_id":"session","status":"{status}"}}"#
            );
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    client.link_session("task", "session").unwrap();
    client
        .set_workflow_state(
            "task",
            "session",
            State::Failed,
            None,
            Some("execution failed"),
        )
        .unwrap();
    server.join().unwrap();
}

#[test]
fn lifecycle_receipt_must_confirm_the_exact_task_and_link() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::new(
        listener.local_addr().unwrap(),
        "synthetic-token",
        "owner/repo",
        7,
    )
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(socket);
        http::read_request(&mut reader).unwrap();
        let body = r#"{"id":8,"external_task_id":"task","external_session_id":"session"}"#;
        write!(
            reader.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    assert_eq!(
        client.link_session("task", "session"),
        Err(Error::OutcomeUnknown)
    );
    server.join().unwrap();
}

#[test]
fn handoff_checks_task_head_branch_and_state_receipt() {
    use codetether_api::forgejo::lifecycle::State;
    for exact in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            Client::new(listener.local_addr().unwrap(), "synthetic", "owner/repo", 7).unwrap();
        let server = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "PATCH");
            assert_eq!(request.target, "/api/v1/repos/owner/repo/agent/tasks/7");
            let Value::Object(mut body) =
                json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
            else {
                panic!()
            };
            assert!(!body.contains_key("external_session_id"));
            assert_eq!(
                body["external_task_id"],
                Value::String("review-child".into())
            );
            body.insert("id".into(), 7_u64.into());
            if !exact {
                body.insert("head_sha".into(), Value::String("wrong".into()));
            }
            let body = json::encode(&Value::Object(body));
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        assert_eq!(
            client.handoff_task(
                "review-child",
                "1234567890123456789012345678901234567890",
                "work",
                State::Running
            ),
            if exact {
                Ok(())
            } else {
                Err(Error::OutcomeUnknown)
            }
        );
        server.join().unwrap();
    }
}

#[test]
fn pre_session_failure_preserves_links_and_checks_exact_receipt() {
    for valid in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            Client::new(listener.local_addr().unwrap(), "synthetic", "org/repo", 7).unwrap();
        let server = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "PATCH");
            assert_eq!(request.target, "/api/v1/repos/org/repo/agent/tasks/7");
            let Value::Object(mut payload) =
                json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
            else {
                panic!()
            };
            assert!(!payload.contains_key("external_session_id"));
            assert_eq!(
                payload.get("error"),
                Some(&Value::String("job_pr_closed".into()))
            );
            payload.insert("id".into(), Value::from(7_u64));
            if !valid {
                payload.insert("error".into(), Value::String("wrong".into()));
            }
            let body = json::encode(&Value::Object(payload));
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut checks = 0;
        let result = client.fail_without_session("task", "job_pr_closed", || {
            checks += 1;
            Ok(())
        });
        assert_eq!(checks, 2);
        assert_eq!(result.is_ok(), valid);
        server.join().unwrap();
    }
}
