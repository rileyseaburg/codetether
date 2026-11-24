use codetether_api::{
    forgejo::{client::Client, publisher::Error},
    http,
    json::{self, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
const ROOT: &str = "/api/v1/repos/org/repo";
const NATIVE: &str = r#"{"id":7,"issue_index":9,"branch":"codetether/issue-9","operation":"fix","status":"running","html_url":"https://forgejo.test/org/repo/agent/tasks/7"}"#;
const ISSUE: &str = r#"{"number":9,"state":"open","title":"Fix this"}"#;
const REPO: &str = r#"{"full_name":"org/repo","default_branch":"main","has_pull_requests":true}"#;
fn head(letter: &str) -> String {
    format!(r#"{{"commit":{{"id":"{}"}}}}"#, letter.repeat(40))
}
fn preparation() -> Vec<(&'static str, String, u16, String)> {
    vec![
        ("GET", format!("{ROOT}/agent/tasks/7"), 200, NATIVE.into()),
        (
            "GET",
            format!("{ROOT}/branches/codetether%2Fissue-9"),
            200,
            head("b"),
        ),
        ("GET", format!("{ROOT}/issues/9"), 200, ISSUE.into()),
        ("GET", ROOT.into(), 200, REPO.into()),
        (
            "GET",
            format!("{ROOT}/compare/main...codetether%2Fissue-9"),
            200,
            format!(
                r#"{{"files":[{{"filename":"src/main.rs"}}],"commits":[{{"sha":"{}"}}]}}"#,
                "b".repeat(40)
            ),
        ),
        (
            "GET",
            format!("{ROOT}/branches/codetether%2Fissue-9"),
            200,
            head("b"),
        ),
    ]
}
fn fixture(steps: Vec<(&'static str, String, u16, String)>) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "org/repo", 7).unwrap();
    let server = thread::spawn(move || {
        for (method, path, status, body) in steps {
            let deadline = Instant::now() + Duration::from_secs(5);
            let socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing {method} {path}");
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
            assert_eq!(request.target, path);
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic".as_slice())
            );
            if method == "POST" {
                let Value::Object(payload) =
                    json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                else {
                    panic!()
                };
                assert_eq!(payload["head"], Value::String("codetether/issue-9".into()));
                assert_eq!(payload["base"], Value::String("main".into()));
                assert_eq!(payload["title"], Value::String("Fix #9: Fix this".into()));
                let Value::String(body) = &payload["body"] else {
                    panic!()
                };
                assert!(body.contains("does not assert that CI is green"));
                assert!(body.contains("<!-- codetether-issue-pr:9 -->"));
            }
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, server)
}
#[test]
fn prepares_from_remote_evidence_and_creates_exact_pr_once() {
    for case in 0..4 {
        let status = if case == 1 { 503 } else { 201 };
        let mut steps = preparation();
        steps.extend(
            preparation()[..3]
                .iter()
                .filter(|(_, path, _, _)| !path.contains("/branches/"))
                .cloned(),
        );
        steps.push((
            "GET",
            format!("{ROOT}/branches/codetether%2Fissue-9"),
            200,
            head("b"),
        ));
        steps.push(("POST",format!("{ROOT}/pulls"),status,format!(r#"{{"number":11,"state":"open","head":{{"ref":"codetether/issue-9","sha":"{}","repo":{{"full_name":"org/repo"}}}},"base":{{"ref":"main"}},"title":"Fix","body":"Created","html_url":"https://forgejo.test/org/repo/pulls/11"}}"#,"b".repeat(40))));
        if case == 2 {
            let row = steps.last_mut().unwrap();
            row.3 = row.3.replace("org/repo", "other/repo");
        }
        if case == 3 {
            let row = steps.last_mut().unwrap();
            row.3 = row.3.replace("main", "wrong-base");
        }
        let (client, server) = fixture(steps);
        let prepared = client.prepare_issue_pr(9, || Ok(())).unwrap();
        assert_eq!(prepared.head, "b".repeat(40));
        let result = client.create_issue_pr(&prepared, || Ok(()));
        if case == 0 {
            assert_eq!(result.unwrap().number, 11);
        } else {
            assert!(matches!(result, Err(Error::OutcomeUnknown)));
        }
        server.join().unwrap();
    }
}
#[test]
fn rejects_stale_head_empty_diff_and_wrong_native_binding() {
    for case in 0..3 {
        let mut steps = preparation();
        match case {
            0 => steps[5].3 = head("c"),
            1 => {
                steps[4].3 = r#"{"files":[],"commits":[]}"#.into();
                steps.truncate(5);
            }
            _ => {
                steps[0].3 = NATIVE.replace("\"issue_index\":9", "\"issue_index\":10");
                steps.truncate(1);
            }
        }
        let (client, server) = fixture(steps);
        assert_eq!(client.prepare_issue_pr(9, || Ok(())), Err(Error::Invalid));
        server.join().unwrap();
    }
}
#[test]
fn authorization_can_stop_reads_before_io_or_after_response() {
    let (client, server) = fixture(vec![]);
    assert_eq!(
        client.prepare_issue_pr(9, || Err(Error::Invalid)),
        Err(Error::Invalid)
    );
    server.join().unwrap();
    let (client, server) = fixture(preparation()[..1].to_vec());
    let mut calls = 0;
    assert_eq!(
        client.prepare_issue_pr(9, || {
            calls += 1;
            if calls == 2 {
                Err(Error::Invalid)
            } else {
                Ok(())
            }
        }),
        Err(Error::Invalid)
    );
    server.join().unwrap();
}

#[test]
fn changed_head_or_revoked_authorization_prevents_post() {
    for revoked in [false, true] {
        let mut steps = preparation();
        steps.push(("GET", format!("{ROOT}/agent/tasks/7"), 200, NATIVE.into()));
        steps.push(("GET", format!("{ROOT}/issues/9"), 200, ISSUE.into()));
        steps.push((
            "GET",
            format!("{ROOT}/branches/codetether%2Fissue-9"),
            200,
            head(if revoked { "b" } else { "c" }),
        ));
        let (client, server) = fixture(steps);
        let prepared = client.prepare_issue_pr(9, || Ok(())).unwrap();
        let mut checks = 0;
        let result = client.create_issue_pr(&prepared, || {
            checks += 1;
            if revoked && checks == 7 {
                Err(Error::Invalid)
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(Error::Invalid)));
        server.join().unwrap();
    }
}
