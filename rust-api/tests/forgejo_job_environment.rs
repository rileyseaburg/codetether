use codetether_api::{
    forgejo::{client::Client, job_environment::Request, publisher::Error},
    http,
    json::Value,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
const REPO: &str = r#"{"full_name":"org/repo","default_branch":"main","clone_url":"https://forgejo.example/org/repo.git"}"#;
fn server(replies: Vec<(&'static str, u16, &'static str)>) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "org/repo", 1).unwrap();
    let handle = thread::spawn(move || {
        for (path, status, body) in replies {
            let deadline = Instant::now() + Duration::from_secs(5);
            let socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing request {path}");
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
            assert_eq!(request.target, path);
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, handle)
}
fn value<'a>(env: &'a [Value], name: &str) -> &'a Value {
    env.iter()
        .find_map(|v| match v {
            Value::Object(o) if o.get("name") == Some(&Value::String(name.into())) => {
                o.get("value")
            }
            _ => None,
        })
        .unwrap()
}
#[test]
fn missing_branch_uses_default_source_but_preserves_requested_target() {
    for (status, body, source) in [
        (404, "{}", "main"),
        (200, r#"{"name":"repair/topic"}"#, "repair/topic"),
    ] {
        let (client, handle) = server(vec![
            ("/api/v1/repos/org/repo", 200, REPO),
            (
                "/api/v1/repos/org/repo/branches/repair%2Ftopic",
                status,
                body,
            ),
        ]);
        let mut checks = 0;
        let env = client
            .job_environment(
                &Request {
                    workspace: "w1",
                    branch: Some("repair/topic"),
                    head: None,
                    pr: None,
                },
                || {
                    checks += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(value(&env, "JOB_GIT_BRANCH"), &Value::String(source.into()));
        assert_eq!(
            value(&env, "JOB_TARGET_BRANCH"),
            &Value::String("repair/topic".into())
        );
        assert_eq!(
            value(&env, "JOB_EXPECTED_HEAD"),
            &Value::String(String::new())
        );
        assert_eq!(checks, 4);
        handle.join().unwrap();
    }
}
#[test]
fn branch_errors_and_wrong_repository_do_not_fall_back() {
    for replies in [
        vec![
            ("/api/v1/repos/org/repo", 200, REPO),
            ("/api/v1/repos/org/repo/branches/main", 500, "{}"),
        ],
        vec![(
            "/api/v1/repos/org/repo",
            200,
            r#"{"full_name":"foreign/repo"}"#,
        )],
    ] {
        let (client, handle) = server(replies);
        assert!(matches!(
            client.job_environment(
                &Request {
                    workspace: "w1",
                    branch: None,
                    head: None,
                    pr: None
                },
                || Ok(())
            ),
            Err(Error::Unavailable)
        ));
        handle.join().unwrap();
    }
}
#[test]
fn rejected_input_and_revoked_authority_prevent_network_access() {
    let (client, handle) = server(vec![]);
    for branch in ["-main", "../main", "main.lock", "x//y", "x y"] {
        assert!(matches!(
            client.job_environment(
                &Request {
                    workspace: "w1",
                    branch: Some(branch),
                    head: None,
                    pr: None
                },
                || panic!("invalid input must be rejected first")
            ),
            Err(Error::Invalid)
        ));
    }
    assert!(matches!(
        client.job_environment(
            &Request {
                workspace: "w1",
                branch: None,
                head: None,
                pr: None
            },
            || Err(Error::Unavailable)
        ),
        Err(Error::Unavailable)
    ));
    handle.join().unwrap();
}
