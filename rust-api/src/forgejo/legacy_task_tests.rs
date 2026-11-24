use super::*;
use crate::json;
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
};
fn parse(s: &str) -> Object {
    let Value::Object(o) = json::parse(s).unwrap() else {
        panic!()
    };
    o
}
fn row() -> Object {
    let mut row = parse(
        r#"{"api_base":"https://forge.example/api/v1","event":"issue_comment","context":{"repo":"owner/repo","number":7,"comment_id":17,"is_pr":false,"body":"@codetether fix this","actor_login":"human"},"attempts":1,"receipt_notified":true,"state":"pending","plan":{"branch":"main","head_sha":"","related_pr":null},"result":null,"native_task_id":42}"#,
    );
    row.insert(
        "delivery_id".into(),
        Value::String(super::super::review_evidence::digest(
            b"https://forge.example/api/v1:owner/repo#7:comment:17",
        )),
    );
    row
}
fn remote() -> Object {
    parse(
        r#"{"id":42,"issue_index":7,"pull_request_index":0,"operation":"fix","idempotency_key":"forgejo-comment:17:codetether/issue-7:fix","head_sha":"","metadata":{"source":"forgejo-agent","comment_id":17,"trigger_actor_login":"human"},"status":"running","token":"must-not-retain","html_url":"https://untrusted.example/"}"#,
    )
}
fn expected(row: &Object) -> Result<Expected, Error> {
    Expected::from_row(
        row,
        "owner/repo",
        "https://forge.example/api/v1",
        &Mentions::new("codetether", ""),
        "codetether",
    )
}
#[test]
fn frozen_issue_and_related_pr_keys_match_legacy_dispatch() {
    let base = row();
    assert_eq!(
        expected(&base).unwrap().verify(&remote()).unwrap(),
        Observation {
            task: 42,
            status: "running".into(),
            idempotency_key: "forgejo-comment:17:codetether/issue-7:fix".into()
        }
    );
    let mut related = base.clone();
    let head = "a".repeat(40);
    let mut plan = parse(
        r#"{"branch":"main","head_sha":"","related_pr":{"number":9,"branch":"feature","head_sha":""}}"#,
    );
    if let Some(Value::Object(mut p)) = plan.remove("related_pr") {
        p.insert("head_sha".into(), Value::String(head.clone()));
        plan.insert("related_pr".into(), Value::Object(p));
    }
    related.insert("plan".into(), Value::Object(plan));
    let e = expected(&related).unwrap();
    assert_eq!(e.pull, 9);
    assert_eq!(e.key, format!("forgejo-comment:17:{head}:fix"));
    let mut pull = base;
    if let Some(Value::Object(mut ctx)) = pull.remove("context") {
        ctx.insert("is_pr".into(), Value::Bool(true));
        pull.insert("context".into(), Value::Object(ctx));
    }
    pull.insert(
        "plan".into(),
        Value::Object(parse(
            r#"{"branch":"pr-branch","head_sha":"","related_pr":null}"#,
        )),
    );
    let e = expected(&pull).unwrap();
    assert_eq!(e.pull, 7);
    assert_eq!(e.key, "forgejo-comment:17:pr-branch:fix");
}
#[test]
fn rejects_mismatched_remote_identity_and_invalid_checkpoints() {
    for (field, value) in [
        ("id", 43_u64.into()),
        ("issue_index", 8_u64.into()),
        ("pull_request_index", 9_u64.into()),
        ("operation", Value::String("review".into())),
        ("idempotency_key", Value::String("other".into())),
        ("head_sha", Value::String("a".repeat(40))),
    ] {
        let mut r = remote();
        r.insert(field.into(), value);
        assert_eq!(
            expected(&row()).unwrap().verify(&r),
            Err(Error::Conflict),
            "{field}"
        );
    }
    for field in ["source", "comment_id", "trigger_actor_login"] {
        let mut r = remote();
        if let Some(Value::Object(mut m)) = r.remove("metadata") {
            m.remove(field);
            r.insert("metadata".into(), Value::Object(m));
        }
        assert_eq!(expected(&row()).unwrap().verify(&r), Err(Error::Invalid));
    }
    for field in ["plan", "native_task_id"] {
        let mut r = row();
        r.insert(field.into(), Value::Null);
        assert!(matches!(expected(&r), Err(Error::Invalid)));
    }
    let mut r = row();
    r.insert(
        "result".into(),
        Value::Object(parse(r#"{"accepted":true,"forgejo_agent_task_id":43}"#)),
    );
    assert!(matches!(expected(&r), Err(Error::Conflict)));
    let mut r = remote();
    r.insert("status".into(), Value::String("unknown".into()));
    assert_eq!(expected(&row()).unwrap().verify(&r), Err(Error::Invalid));
}
fn peer() -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "owner/repo", "test-token").unwrap();
    let worker = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let request = crate::http::read_request(&mut reader).unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, "/api/v1/repos/owner/repo/agent/tasks/42");
        assert!(request.headers.iter().any(
            |h| h.name.eq_ignore_ascii_case("authorization") && h.value == b"token test-token"
        ));
        let body = json::encode(&Value::Object(remote()));
        write!(
            reader.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    (client, worker)
}
#[test]
fn fixed_destination_read_reauthorizes_after_response() {
    for revoked in [false, true] {
        let (client, worker) = peer();
        let mut calls = 0;
        let result = client.inspect(
            &row(),
            "https://forge.example/api/v1",
            &Mentions::new("codetether", ""),
            "codetether",
            || {
                calls += 1;
                if revoked && calls == 3 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            },
        );
        worker.join().unwrap();
        assert_eq!(calls, 3);
        if revoked {
            assert_eq!(result, Err(Error::Forbidden));
        } else {
            let observed = result.unwrap();
            assert_eq!(observed.task, 42);
            assert_eq!(observed.status, "running");
        }
    }
}
#[test]
fn forbidden_or_unbound_rows_cannot_reach_provider() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "owner/repo", "test-token").unwrap();
    let mentions = Mentions::new("codetether", "");
    assert_eq!(
        client.inspect(
            &row(),
            "https://forge.example/api/v1",
            &mentions,
            "codetether",
            || Err(Error::Forbidden)
        ),
        Err(Error::Forbidden)
    );
    assert_eq!(
        client.inspect(
            &row(),
            "https://wrong.example/api/v1",
            &mentions,
            "codetether",
            || Ok(())
        ),
        Err(Error::Forbidden)
    );
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}
