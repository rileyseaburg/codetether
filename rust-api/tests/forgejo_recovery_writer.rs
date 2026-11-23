use codetether_api::{
    forgejo::{client::Client, publisher::Error},
    http,
    json::{self, Object, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PR: &str = r#"{"number":9,"state":"open","head":{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","ref":"repair","repo":{"full_name":"org/repo"}},"base":{"sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"title":"Repair","body":"","html_url":"https://forgejo.example/org/repo/pulls/9"}"#;
const TASK: &str =
    r#"{"id":7,"issue_index":3,"operation":"fix","status":"completed","branch":"repair"}"#;
fn server(replies: Vec<String>) -> (Client, thread::JoinHandle<()>) {
    server_at(replies, false)
}
fn server_at(replies: Vec<String>, native_only: bool) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "org/repo", 7).unwrap();
    let handle = thread::spawn(move || {
        for (i, body) in replies.into_iter().enumerate() {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "missing expected request"
                        );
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
            assert_eq!(
                request.target,
                if native_only || i == 1 {
                    "/api/v1/repos/org/repo/agent/tasks/7"
                } else {
                    "/api/v1/repos/org/repo/pulls/9"
                }
            );
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, handle)
}
fn row(s: &str) -> Object {
    let Value::Object(o) = json::parse(s).unwrap() else {
        panic!()
    };
    o
}
#[test]
fn observed_native_writer_can_prepare_only_the_matching_managed_source() {
    let (client, handle) = server(vec![PR.into(), TASK.into(), PR.into()]);
    let mut checks = 0;
    let observation = client
        .observe_recovery_writer(9, HEAD, 3, || {
            checks += 1;
            Ok(())
        })
        .unwrap();
    handle.join().unwrap();
    assert_eq!(checks, 3);
    assert_eq!(observation.issue(), 3);
    assert_eq!(observation.pull_request().head_sha, HEAD);
    let owner = row(
        r#"{"id":"owner","tenant_id":"t","workspace_id":"review","status":"completed","result":"Fix parser","metadata":{"source":"forgejo-review-owner","review_owner":true,"repo":"org/repo","pr_number":9,"pr_head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","branch_name":"repair","review_attempt":1,"review_verdict":"CHANGES_REQUESTED"}}"#,
    );
    let mut source = row(
        r#"{"id":"source","tenant_id":"t","workspace_id":"writer","metadata":{"source":"forgejo-webhook","repo":"org/repo","forgejo_published_pr":{"number":9},"issue_number":3,"forgejo_agent_task_id":7}}"#,
    );
    let history = codetether_api::forgejo::recovery_plan::History {
        total: 0,
        active: false,
        same_attempt: false,
    };
    assert_eq!(
        observation
            .prepare(&owner, &source, &history, false)
            .unwrap()
            .workspace,
        "writer"
    );
    source.insert("tenant_id".into(), Value::String("foreign".into()));
    assert!(
        observation
            .prepare(&owner, &source, &history, false)
            .is_err()
    );
}
#[test]
fn rejects_cancelled_mismatched_forked_and_moving_writers() {
    let mut cases = vec![
        vec![PR.replace("org/repo", "fork/repo")],
        vec![PR.replace("\"state\":\"open\"", "\"state\":\"closed\"")],
        vec![PR.replace("\"number\":9", "\"number\":9,\"draft\":true")],
    ];
    for task in [
        TASK.replace("\"id\":7", "\"id\":8"),
        TASK.replace("\"issue_index\":3", "\"issue_index\":4"),
        TASK.replace("\"completed\"", "\"cancelled\""),
        TASK.replace("\"completed\"", "\"unknown\""),
        TASK.replace("\"fix\"", "\"review\""),
        TASK.replace("\"repair\"", "\"other\""),
    ] {
        cases.push(vec![PR.into(), task]);
    }
    for pr in [
        PR.replace(HEAD, "cccccccccccccccccccccccccccccccccccccccc"),
        PR.replace(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "dddddddddddddddddddddddddddddddddddddddd",
        ),
        PR.replace("\"repair\"", "\"other\""),
        PR.replace("org/repo", "fork/repo"),
    ] {
        cases.push(vec![PR.into(), TASK.into(), pr]);
    }
    for replies in cases {
        let (client, handle) = server(replies);
        assert!(
            client
                .observe_recovery_writer(9, HEAD, 3, || Ok(()))
                .is_err()
        );
        handle.join().unwrap();
    }
}
#[test]
fn authorization_is_rechecked_before_reading_the_native_task() {
    let (client, handle) = server(vec![PR.into()]);
    let mut checks = 0;
    assert!(matches!(
        client.observe_recovery_writer(9, HEAD, 3, || {
            checks += 1;
            if checks == 2 {
                Err(Error::Unavailable)
            } else {
                Ok(())
            }
        }),
        Err(Error::Unavailable)
    ));
    handle.join().unwrap();
    assert_eq!(checks, 2);
}

#[test]
fn native_cancellation_is_observable_without_an_old_head_snapshot() {
    for status in [
        "pending",
        "accepted",
        "running",
        "completed",
        "failed",
        "cancelled",
    ] {
        let body = TASK.replace("completed", status);
        let (client, handle) = server_at(vec![body.clone()], true);
        let mut checks = 0;
        let observed = client
            .read_recovery_request(3, "repair", || {
                checks += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(observed, row(&body));
        assert_eq!(checks, 1);
        handle.join().unwrap();
    }
    for body in [
        TASK.replace("completed", "unknown"),
        TASK.replace("repair", "other"),
        TASK.replace("\"id\":7", "\"id\":8"),
        TASK.replace("\"issue_index\":3", "\"issue_index\":4"),
        TASK.replace("fix", "review"),
    ] {
        let (client, handle) = server_at(vec![body], true);
        assert!(
            client
                .read_recovery_request(3, "repair", || Ok(()))
                .is_err()
        );
        handle.join().unwrap();
    }
}
