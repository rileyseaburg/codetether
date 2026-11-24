use codetether_api::{
    forgejo::{
        client::Client,
        comments::{TerminalComment, TriageComment},
        publisher::Error,
        triage::Decision,
    },
    http,
    json::{self, Object, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};

fn comment() -> TerminalComment {
    TerminalComment::new("task-1", "## CodeTether\n\nTask failed.").unwrap()
}
fn serve(responses: Vec<(String, u16, Value)>) -> (Client, thread::JoinHandle<()>) {
    serve_body(responses, comment().body().into())
}
fn serve_body(
    responses: Vec<(String, u16, Value)>,
    expected: String,
) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(
        listener.local_addr().unwrap(),
        "synthetic",
        "owner/repo name",
        7,
    )
    .unwrap();
    let server = thread::spawn(move || {
        for (target, status, body) in responses {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.target, target);
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic".as_slice())
            );
            if request.method == "POST" {
                let Value::Object(payload) =
                    json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                else {
                    panic!()
                };
                assert_eq!(payload["body"], Value::String(expected.clone()));
            } else {
                assert_eq!(request.method, "GET");
            }
            let body = json::encode(&body);
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, server)
}
fn path(page: usize) -> String {
    format!("/api/v1/repos/owner/repo%20name/issues/9/comments?page={page}&limit=50")
}
fn row(id: u64, body: &str) -> Value {
    Value::Object(Object::from([
        ("id".into(), id.into()),
        ("body".into(), Value::String(body.into())),
    ]))
}
#[test]
fn short_pages_do_not_hide_a_later_marker() {
    let (client, server) = serve(vec![
        (path(1), 200, Value::Array(vec![row(1, "ordinary")])),
        (path(2), 200, Value::Array(vec![row(2, comment().body())])),
        (path(3), 200, Value::Array(vec![])),
    ]);
    let mut checks = 0;
    assert_eq!(
        client.find_terminal_comment(9, &comment(), || {
            checks += 1;
            Ok(())
        }),
        Ok(Some(2))
    );
    assert_eq!(checks, 3);
    server.join().unwrap();
}
#[test]
fn duplicate_pages_and_duplicate_markers_are_not_complete_scans() {
    for duplicate_marker in [false, true] {
        let (client, server) = serve(vec![
            (path(1), 200, Value::Array(vec![row(1, comment().body())])),
            (
                path(2),
                200,
                Value::Array(vec![row(
                    if duplicate_marker { 2 } else { 1 },
                    comment().body(),
                )]),
            ),
        ]);
        assert_eq!(
            client.find_terminal_comment(9, &comment(), || Ok(())),
            Err(Error::Unavailable)
        );
        server.join().unwrap();
    }
}
#[test]
fn authorization_is_rechecked_before_next_page_and_before_post() {
    let (client, server) = serve(vec![(path(1), 200, Value::Array(vec![row(1, "ordinary")]))]);
    let mut checks = 0;
    assert_eq!(
        client.find_terminal_comment(9, &comment(), || {
            checks += 1;
            if checks == 1 {
                Ok(())
            } else {
                Err(Error::Invalid)
            }
        }),
        Err(Error::Invalid)
    );
    server.join().unwrap();
    assert_eq!(
        client.create_terminal_comment(9, &comment(), || Err(Error::Invalid)),
        Err(Error::Invalid)
    );
}
#[test]
fn post_requires_exact_created_receipt_and_never_retries() {
    for (status, body, expected) in [
        (201, row(12, comment().body()), Ok(12)),
        (201, row(12, "different"), Err(Error::OutcomeUnknown)),
        (201, row(0, comment().body()), Err(Error::OutcomeUnknown)),
        (500, row(12, comment().body()), Err(Error::OutcomeUnknown)),
        (200, row(12, comment().body()), Err(Error::OutcomeUnknown)),
    ] {
        let (client, server) = serve(vec![(
            "/api/v1/repos/owner/repo%20name/issues/9/comments".into(),
            status,
            body,
        )]);
        assert_eq!(
            client.create_terminal_comment(9, &comment(), || Ok(())),
            expected
        );
        server.join().unwrap();
    }
}
#[test]
fn malformed_and_failed_lists_do_not_authorize_creation() {
    for (status, body) in [
        (200, row(1, "not a list")),
        (403, Value::Array(vec![])),
        (200, Value::Array(vec![row(0, "invalid")])),
    ] {
        let (client, server) = serve(vec![(path(1), status, body)]);
        assert_eq!(
            client.find_terminal_comment(9, &comment(), || Ok(())),
            Err(Error::Unavailable)
        );
        server.join().unwrap();
    }
    for id in ["", "injected -->", "task\nspoof"] {
        assert!(TerminalComment::new(id, "message").is_err());
    }
}

#[test]
fn recorded_intents_keep_the_original_body_and_exact_task_marker() {
    let original = TerminalComment::new("task", "Original body with an old signed link").unwrap();
    let restored = TerminalComment::from_recorded("task", original.body()).unwrap();
    assert_eq!(restored.body(), original.body());
    assert!(TerminalComment::from_recorded("other", original.body()).is_err());
    assert!(TerminalComment::from_recorded("task", "missing marker").is_err());
}

#[test]
fn triage_comments_preserve_legacy_marker_and_recorded_explanation() {
    let comment = TriageComment::new("code-task", 9, &Decision::Duplicate { number: 7 }).unwrap();
    assert_eq!(
        comment.body(),
        "## CodeTether triage\n\nClosing as a duplicate of #7, which already covers this defect. No code was changed.\n\n<!-- codetether-triage:code-task -->"
    );
    assert_eq!(
        TriageComment::from_recorded("code-task", comment.body())
            .unwrap()
            .body(),
        comment.body()
    );
    assert!(TriageComment::from_recorded("other", comment.body()).is_err());
    assert!(TriageComment::new("code-task", 9, &Decision::Proceed).is_err());
    for number in [0, 9, u64::MAX] {
        assert!(TriageComment::new("code-task", 9, &Decision::Duplicate { number }).is_err());
    }
    for reason in ["injected\nline", "<!-- codetether-triage:forged -->"] {
        assert!(
            TriageComment::new(
                "code-task",
                9,
                &Decision::NotNeeded {
                    reason: reason.into()
                }
            )
            .is_err()
        );
    }
    assert!(
        TriageComment::new(
            "code-task",
            9,
            &Decision::NotNeeded {
                reason: String::new()
            }
        )
        .unwrap()
        .body()
        .contains("The evidence describes expected behaviour.")
    );
}
#[test]
fn triage_reconciliation_requires_exact_recorded_text() {
    let comment = TriageComment::new("code-task", 9, &Decision::Duplicate { number: 7 }).unwrap();
    let (client, server) = serve(vec![
        (path(1), 200, Value::Array(vec![row(1, comment.body())])),
        (path(2), 200, Value::Array(vec![])),
    ]);
    assert_eq!(
        client.find_triage_comment(9, &comment, || Ok(())),
        Ok(Some(1))
    );
    server.join().unwrap();
    let (client, server) = serve(vec![(
        path(1),
        200,
        Value::Array(vec![row(
            1,
            "changed explanation\n\n<!-- codetether-triage:code-task -->",
        )]),
    )]);
    assert_eq!(
        client.find_triage_comment(9, &comment, || Ok(())),
        Err(Error::Unavailable)
    );
    server.join().unwrap();
}
#[test]
fn triage_post_requires_exact_receipt() {
    let comment = TriageComment::new("code-task", 9, &Decision::Duplicate { number: 7 }).unwrap();
    for (status, body, expected) in [
        (201, comment.body(), Ok(10)),
        (201, "changed explanation", Err(Error::OutcomeUnknown)),
        (503, comment.body(), Err(Error::OutcomeUnknown)),
    ] {
        let (client, server) = serve_body(
            vec![(
                "/api/v1/repos/owner/repo%20name/issues/9/comments".into(),
                status,
                row(10, body),
            )],
            comment.body().into(),
        );
        assert_eq!(
            client.create_triage_comment(9, &comment, || Ok(())),
            expected
        );
        server.join().unwrap();
    }
}

fn finished_workflow() -> codetether_api::forgejo::workflow::State {
    use codetether_api::forgejo::workflow::{Event, State, Status, Verdict};
    let mut state = State::new(false, false);
    state.apply(Event::Dispatched("prepare-1".into())).unwrap();
    state
        .apply(Event::Terminal {
            task: "prepare-1".into(),
            status: Status::Completed,
            verdict: Verdict::Unknown,
            review_owner: false,
        })
        .unwrap();
    state.apply(Event::Dispatched("code-1".into())).unwrap();
    state
        .apply(Event::Terminal {
            task: "code-1".into(),
            status: Status::Failed,
            verdict: Verdict::Unknown,
            review_owner: false,
        })
        .unwrap();
    state
}
#[test]
fn workflow_completion_explains_failure_and_preserves_marker() {
    use codetether_api::forgejo::{
        comments::WorkflowComment,
        workflow::{Event, State},
    };
    let state = finished_workflow();
    let comment = WorkflowComment::new(42, &state).unwrap();
    assert!(comment.body().contains("status `failed`"));
    assert!(
        comment
            .body()
            .contains("The implementation task did not complete.")
    );
    assert!(comment.body().contains("Completed stages: prepare."));
    assert!(comment.body().contains("Last CodeTether task: `code-1`."));
    assert!(
        comment
            .body()
            .ends_with("<!-- codetether-temporal:42:1 -->")
    );
    assert_eq!(
        WorkflowComment::from_recorded(42, 1, comment.body())
            .unwrap()
            .body(),
        comment.body()
    );
    assert!(WorkflowComment::from_recorded(42, 2, comment.body()).is_err());
    assert!(WorkflowComment::new(0, &state).is_err());
    assert!(WorkflowComment::new(42, &State::new(false, false)).is_err());
    let mut state = State::new(false, false);
    state
        .apply(Event::ActivityFailed(
            "private exception token=synthetic".into(),
        ))
        .unwrap();
    let comment = WorkflowComment::new(42, &state).unwrap();
    assert!(!comment.body().contains("synthetic"));
    assert!(comment.body().contains("The workflow did not complete."));
}
#[test]
fn workflow_completion_delivery_requires_exact_saved_text() {
    use codetether_api::forgejo::comments::WorkflowComment;
    let comment = WorkflowComment::new(42, &finished_workflow()).unwrap();
    let (client, server) = serve_body(
        vec![(
            "/api/v1/repos/owner/repo%20name/issues/9/comments".into(),
            201,
            row(99, comment.body()),
        )],
        comment.body().into(),
    );
    assert_eq!(
        client.create_workflow_comment(9, &comment, || Ok(())),
        Ok(99)
    );
    server.join().unwrap();
    let (client, server) = serve(vec![
        (path(1), 200, Value::Array(vec![row(99, comment.body())])),
        (path(2), 200, Value::Array(vec![])),
    ]);
    assert_eq!(
        client.find_workflow_comment(9, &comment, || Ok(())),
        Ok(Some(99))
    );
    server.join().unwrap();
    let (client, server) = serve(vec![(
        path(1),
        200,
        Value::Array(vec![row(
            99,
            "changed\n\n<!-- codetether-temporal:42:1 -->",
        )]),
    )]);
    assert_eq!(
        client.find_workflow_comment(9, &comment, || Ok(())),
        Err(Error::Unavailable)
    );
    server.join().unwrap();
}
