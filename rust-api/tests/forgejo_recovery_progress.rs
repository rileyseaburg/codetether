use codetether_api::{
    forgejo::{
        client::Client,
        recovery_progress::{Progress, changed_descendant},
    },
    json::{self, Object, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
fn comparison(commits: Vec<(&str, Vec<&str>)>) -> Object {
    Object::from([
        ("total_commits".into(), (commits.len() as u64).into()),
        (
            "commits".into(),
            Value::Array(
                commits
                    .into_iter()
                    .map(|(id, parents)| {
                        Value::Object(Object::from([
                            ("sha".into(), Value::String(id.into())),
                            (
                                "parents".into(),
                                Value::Array(
                                    parents
                                        .into_iter()
                                        .map(|p| {
                                            Value::Object(Object::from([(
                                                "sha".into(),
                                                Value::String(p.into()),
                                            )]))
                                        })
                                        .collect(),
                                ),
                            ),
                        ]))
                    })
                    .collect(),
            ),
        ),
        (
            "files".into(),
            Value::Array(vec![Value::Object(Object::from([(
                "filename".into(),
                Value::String("src/main.rs".into()),
            )]))]),
        ),
    ])
}
fn pr(head: &str) -> String {
    format!(
        r#"{{"number":9,"state":"open","head":{{"sha":"{head}","ref":"repair","repo":{{"full_name":"org/repo"}}}},"base":{{"sha":"{}"}},"title":"Repair","body":"","html_url":"https://forgejo.example/pr/9"}}"#,
        "d".repeat(40)
    )
}
fn serve(replies: Vec<(String, String)>) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "org/repo", 7).unwrap();
    let server = thread::spawn(move || {
        for (path, body) in replies {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline);
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = codetether_api::http::read_request(&mut reader).unwrap();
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
    (client, server)
}
#[test]
fn comparison_requires_a_changed_descendant_not_a_disconnected_parent_mention() {
    let old = "a".repeat(40);
    let mid = "b".repeat(40);
    let new = "c".repeat(40);
    let alien = "e".repeat(40);
    let valid = comparison(vec![(&new, vec![&mid]), (&mid, vec![&old])]);
    assert!(changed_descendant(&valid, &old, &new));
    assert!(!changed_descendant(
        &comparison(vec![(&new, vec![&alien]), (&mid, vec![&old])]),
        &old,
        &new
    ));
    assert!(!changed_descendant(
        &comparison(vec![(&new, vec![&mid]), (&mid, vec![&new, &old])]),
        &old,
        &new
    ));
    assert!(!changed_descendant(
        &comparison(vec![(&new, vec![&old]), (&new, vec![&old])]),
        &old,
        &new
    ));
    let mut truncated = valid.clone();
    truncated.insert("total_commits".into(), 3_u64.into());
    assert!(!changed_descendant(&truncated, &old, &new));
    let mut empty = valid;
    empty.insert("files".into(), Value::Array(vec![]));
    assert!(!changed_descendant(&empty, &old, &new));
}
#[test]
fn changed_head_is_verified_and_rechecked_before_returning_progress() {
    let old = "a".repeat(40);
    let new = "c".repeat(40);
    for moved in [false, true] {
        let path = "/api/v1/repos/org/repo/pulls/9".to_owned();
        let replies = vec![
            (path.clone(), pr(&new)),
            (
                format!(
                    "/api/v1/repos/org/repo/compare/{old}...{new}?files=true&verification=false"
                ),
                json::encode(&Value::Object(comparison(vec![(&new, vec![&old])]))),
            ),
            (path, pr(if moved { &old } else { &new })),
        ];
        let (client, server) = serve(replies);
        let result =
            client.observe_recovery_progress(9, &old, "repair", &Object::new(), &[], || Ok(()));
        server.join().unwrap();
        if moved {
            assert!(result.is_err())
        } else {
            assert_eq!(result.unwrap(), Progress::NewHead { head: new.clone() })
        }
    }
}
#[test]
fn same_head_requires_new_successful_required_validation() {
    let head = "a".repeat(40);
    for previous_success in [false, true] {
        let path = "/api/v1/repos/org/repo/pulls/9".to_owned();
        let status = format!(
            r#"{{"sha":"{head}","total_count":1,"statuses":[{{"id":1,"context":"CI","status":"success","description":"passed"}}]}}"#
        );
        let end = format!(r#"{{"sha":"{head}","total_count":1,"statuses":[]}}"#);
        let (client, server) = serve(vec![
            (path.clone(), pr(&head)),
            (
                format!("/api/v1/repos/org/repo/commits/{head}/status?page=1&limit=50"),
                status,
            ),
            (
                format!("/api/v1/repos/org/repo/commits/{head}/status?page=2&limit=50"),
                end,
            ),
            (path, pr(&head)),
        ]);
        let Value::Object(previous) = json::parse(&format!(
            r#"{{"review_context":{{"ci":[{{"context":"CI","status":"{}"}}]}}}}"#,
            if previous_success {
                "success"
            } else {
                "pending"
            }
        ))
        .unwrap() else {
            panic!()
        };
        let result = client
            .observe_recovery_progress(9, &head, "repair", &previous, &["CI".into()], || Ok(()))
            .unwrap();
        server.join().unwrap();
        if previous_success {
            assert_eq!(
                result,
                Progress::Unverified {
                    reason: "no_verified_commit_or_validation"
                }
            )
        } else {
            assert_eq!(result, Progress::Validation { head: head.clone() })
        }
    }
}
