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

fn audit(s: &str) -> codetether_api::json::Object {
    let Value::Object(o) = codetether_api::json::parse(s).unwrap() else {
        panic!()
    };
    o
}
const LOCAL_AUDIT: &str = r#"{"workspace_clean":true,"stash_empty":true,"audit_diagnostic":"audit_local_refs_only","local_branch_heads":{"refs/heads/repair":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}"#;
const REPAIR: &str =
    r#"{"name":"repair","commit":{"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}"#;
const AHEAD: &str =
    r#"{"name":"repair","commit":{"id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}"#;
const COMPARE: &str = "/api/v1/repos/org/repo/compare/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb...aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
#[test]
fn cleanup_requires_remote_reachability_not_commit_existence() {
    for (body, expected) in [
        (r#"{"total_commits":0,"commits":[]}"#, true),
        (r#"{"total_commits":1,"commits":[{}]}"#, false),
        (r#"{"total_commits":0,"commits":[{}]}"#, false),
    ] {
        let mut replies = vec![
            ("/api/v1/repos/org/repo/branches/repair", 200, AHEAD),
            (COMPARE, 200, body),
        ];
        if !expected {
            replies.extend([
                ("/api/v1/repos/org/repo", 200, REPO),
                ("/api/v1/repos/org/repo/branches/main", 404, "{}"),
            ]);
        }
        let (client, handle) = server(replies);
        assert_eq!(
            client
                .job_audit_remote(&audit(LOCAL_AUDIT), None, || Ok(()))
                .unwrap(),
            expected
        );
        handle.join().unwrap();
    }
}
#[test]
fn cleanup_checks_all_branches_and_permits_unpushed_base_only_branch() {
    let evidence = audit(
        r#"{"workspace_clean":true,"stash_empty":true,"audit_diagnostic":"audit_local_refs_only","local_branch_heads":{"refs/heads/repair":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","refs/heads/topic":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}"#,
    );
    let (client, handle) = server(vec![
        ("/api/v1/repos/org/repo/branches/repair", 200, REPAIR),
        ("/api/v1/repos/org/repo/branches/topic", 404, "{}"),
        ("/api/v1/repos/org/repo", 200, REPO),
        (
            "/api/v1/repos/org/repo/branches/main",
            200,
            r#"{"name":"main","commit":{"id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}"#,
        ),
    ]);
    assert!(client.job_audit_remote(&evidence, None, || Ok(())).unwrap());
    handle.join().unwrap();
}
#[test]
fn cleanup_rejects_malformed_dirty_or_untrusted_local_audits_without_requests() {
    let (client, handle) = server(vec![]);
    for (key, value) in [
        ("workspace_clean", Value::Bool(false)),
        ("stash_empty", Value::Bool(false)),
        ("audit_diagnostic", Value::String("unchecked".into())),
        ("local_branch_heads", Value::String("invalid".into())),
        (
            "local_branch_heads",
            Value::Object(audit(
                r#"{"refs/remotes/origin/main":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
            )),
        ),
    ] {
        let mut evidence = audit(LOCAL_AUDIT);
        evidence.insert(key.into(), value);
        assert!(
            !client
                .job_audit_remote(&evidence, None, || panic!(
                    "no network authorization for invalid audit"
                ))
                .unwrap()
        );
    }
    handle.join().unwrap();
}
#[test]
fn cleanup_legacy_audit_is_conservative_and_rechecks_authorization() {
    let evidence =
        audit(r#"{"cleanup_eligible":true,"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#);
    let (client, handle) = server(vec![("/api/v1/repos/org/repo/branches/repair", 200, AHEAD)]);
    assert!(
        !client
            .job_audit_remote(&evidence, Some("repair"), || Ok(()))
            .unwrap()
    );
    handle.join().unwrap();
    let (client, handle) = server(vec![(
        "/api/v1/repos/org/repo/branches/repair",
        200,
        REPAIR,
    )]);
    let mut checks = 0;
    assert!(matches!(
        client.job_audit_remote(&audit(LOCAL_AUDIT), None, || {
            checks += 1;
            if checks == 2 {
                Err(Error::Unavailable)
            } else {
                Ok(())
            }
        }),
        Err(Error::Unavailable)
    ));
    assert_eq!(checks, 2);
    handle.join().unwrap();
}

#[test]
fn checked_environment_distinguishes_obsolete_prs_from_malformed_responses() {
    use codetether_api::forgejo::job_environment::{Error as JobError, Rejection};
    for (body, expected) in [
        (
            r#"{"number":9,"state":"closed"}"#,
            JobError::Rejected(Rejection::PrClosed),
        ),
        (
            r#"{"number":9,"state":"open","head":{"repo":{"full_name":"other/repo"}}}"#,
            JobError::Rejected(Rejection::ForkNotAuthorized),
        ),
        (
            r#"{"number":9,"state":"open","head":{"repo":{"full_name":"org/repo"},"sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}"#,
            JobError::Rejected(Rejection::HeadAdvanced),
        ),
        (
            r#"{"number":9,"state":"open","head":{"repo":{"full_name":"org/repo"},"sha":"invalid"}}"#,
            JobError::Unavailable,
        ),
        (r#"{"number":10,"state":"closed"}"#, JobError::Unavailable),
    ] {
        let (client, handle) = server(vec![
            ("/api/v1/repos/org/repo", 200, REPO),
            ("/api/v1/repos/org/repo/pulls/9", 200, body),
        ]);
        assert_eq!(
            client.job_environment_checked(
                &Request {
                    workspace: "w1",
                    branch: None,
                    head: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                    pr: Some(9)
                },
                || Ok(())
            ),
            Err(expected)
        );
        handle.join().unwrap();
    }
}
