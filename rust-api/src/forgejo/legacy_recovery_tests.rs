use super::*;
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
};
const ISSUE: &str = r#"{"number":7,"state":"open","body":"@codetether fix the renderer","user":{"login":"human"},"html_url":"https://forge.example/owner/repo/issues/7"}"#;
const REPO: &str = r#"{"full_name":"owner/repo","token":"discard-me"}"#;
const EMPTY: &str = r#"{"tasks":[],"total_count":0}"#;
fn peer(responses: Vec<(&str, String)>) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "owner/repo", "test-token").unwrap();
    let responses: Vec<(String, String)> =
        responses.into_iter().map(|(p, b)| (p.into(), b)).collect();
    let handle = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        for (path, body) in responses {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline, "missing {path}");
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
            assert_eq!(request.target, path);
            assert!(
                request
                    .headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case("authorization")
                        && h.value == b"token test-token")
            );
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, handle)
}
fn body_delivery() -> Delivery {
    Delivery::from_record("owner/repo", 7, "issues", "owner/repo#7:issues:body").unwrap()
}
fn responses(issue: &str) -> Vec<(&'static str, String)> {
    vec![
        (
            "/api/v1/repos/owner/repo/agent/tasks?issue_index=7&limit=1",
            EMPTY.into(),
        ),
        ("/api/v1/repos/owner/repo/issues/7", issue.into()),
        ("/api/v1/repos/owner/repo", REPO.into()),
    ]
}
#[test]
fn recovered_body_uses_canonical_intent_without_retaining_credentials() {
    let (client, peer) = peer(responses(ISSUE));
    let mut checks = 0;
    let Outcome::Eligible(event) = client
        .inspect(
            &body_delivery(),
            &Mentions::new("codetether", ""),
            "codetether",
            || {
                checks += 1;
                Ok(())
            },
        )
        .unwrap()
    else {
        panic!()
    };
    peer.join().unwrap();
    assert_eq!(checks, 7);
    assert_eq!(event.delivery_key(), "owner/repo#7:issues:body");
    assert_eq!(event.context()["actionable"], Value::Bool(true));
    assert!(!json::encode(&Value::Object(event.context().clone())).contains("discard-me"));
}
#[test]
fn key_must_match_stored_repository_number_event_and_canonical_comment() {
    for (repo, n, event, key) in [
        ("owner/repo", 7, "issues", "other/repo#7:issues:body"),
        ("owner/repo", 7, "issues", "owner/repo#8:issues:body"),
        ("owner/repo", 7, "issues", "owner/repo#7:comment:8"),
        ("owner/repo", 7, "issue_comment", "owner/repo#7:comment:0"),
        ("owner/repo", 7, "issue_comment", "owner/repo#7:comment:08"),
        ("owner/repo", 7, "status", "owner/repo#7:issues:body"),
    ] {
        assert_eq!(
            Delivery::from_record(repo, n, event, key),
            Err(Error::Invalid)
        );
    }
    assert!(Delivery::from_record("owner/repo", 7, "issue", "owner/repo#7:issue:body").is_ok());
    assert!(
        Delivery::from_record(
            "owner/repo",
            7,
            "pull_request_comment",
            "owner/repo#7:comment:8"
        )
        .is_ok()
    );
}
#[test]
fn existing_tasks_and_malformed_task_responses_never_recover() {
    for (body, blocked) in [
        (r#"{"tasks":[{"id":1}],"total_count":1}"#, true),
        (r#"{"tasks":[],"total_count":2}"#, true),
        (r#"{"tasks":null}"#, false),
        (r#"{"tasks":[],"total_count":-1}"#, false),
    ] {
        let (client, p) = peer(vec![(
            "/api/v1/repos/owner/repo/agent/tasks?issue_index=7&limit=1",
            body.into(),
        )]);
        let result = client.inspect(
            &body_delivery(),
            &Mentions::new("codetether", ""),
            "codetether",
            || Ok(()),
        );
        if blocked {
            assert!(matches!(
                result,
                Ok(Outcome::Ineligible("existing-native-work"))
            ));
        } else {
            assert!(matches!(result, Err(Error::Invalid)));
        }
        p.join().unwrap();
    }
}
#[test]
fn comment_identity_and_full_issue_path_are_required() {
    let delivery = Delivery::from_record(
        "owner/repo",
        7,
        "pull_request_comment",
        "owner/repo#7:comment:8",
    )
    .unwrap();
    for (id, path, accepted) in [
        (8, "owner/repo", true),
        (9, "owner/repo", false),
        (8, "other/repo", false),
    ] {
        let mut rows = responses(ISSUE);
        rows.push(("/api/v1/repos/owner/repo/issues/comments/8",format!(r#"{{"id":{id},"body":"@codetether fix it","user":{{"login":"human"}},"issue_url":"https://forge.example/api/v1/repos/{path}/issues/7"}}"#)));
        let (client, p) = peer(rows);
        let result = client.inspect(
            &delivery,
            &Mentions::new("codetether", ""),
            "codetether",
            || Ok(()),
        );
        assert_eq!(matches!(result, Ok(Outcome::Eligible(_))), accepted);
        p.join().unwrap();
    }
}
#[test]
fn bots_and_nonactionable_current_bodies_do_not_recover() {
    for issue in [
        ISSUE.replace("human", "custom-bot"),
        ISSUE.replace("fix the renderer", "hello"),
    ] {
        let (client, p) = peer(responses(&issue));
        assert!(matches!(
            client.inspect(
                &body_delivery(),
                &Mentions::new("codetether", "custom-bot"),
                "codetether",
                || Ok(())
            ),
            Ok(Outcome::Ineligible(_))
        ));
        p.join().unwrap();
    }
}
#[test]
fn revocation_after_network_read_stops_before_further_io() {
    let (client, p) = peer(vec![(
        "/api/v1/repos/owner/repo/agent/tasks?issue_index=7&limit=1",
        EMPTY.into(),
    )]);
    let mut checks = 0;
    assert!(matches!(
        client.inspect(
            &body_delivery(),
            &Mentions::new("codetether", ""),
            "codetether",
            || {
                checks += 1;
                if checks == 2 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            }
        ),
        Err(Error::Forbidden)
    ));
    p.join().unwrap();
    let foreign =
        Delivery::from_record("other/repo", 7, "issues", "other/repo#7:issues:body").unwrap();
    assert!(matches!(
        client.inspect(
            &foreign,
            &Mentions::new("codetether", ""),
            "codetether",
            || panic!("wrong repository authorized")
        ),
        Err(Error::Forbidden)
    ));
}

#[test]
fn closed_or_mismatched_provider_identity_never_becomes_eligible() {
    for (issue, closed) in [
        (ISSUE.replace("\"open\"", "\"closed\""), true),
        (ISSUE.replace("\"number\":7", "\"number\":8"), false),
        (
            ISSUE.replace("\"number\":7", "\"number\":7,\"index\":8"),
            false,
        ),
    ] {
        let (client, p) = peer(vec![
            (
                "/api/v1/repos/owner/repo/agent/tasks?issue_index=7&limit=1",
                EMPTY.into(),
            ),
            ("/api/v1/repos/owner/repo/issues/7", issue),
        ]);
        let result = client.inspect(
            &body_delivery(),
            &Mentions::new("codetether", ""),
            "codetether",
            || Ok(()),
        );
        if closed {
            assert!(matches!(result, Ok(Outcome::Ineligible("issue-not-open"))));
        } else {
            assert!(matches!(result, Err(Error::Invalid)));
        }
        p.join().unwrap();
    }
    let mut rows = responses(ISSUE);
    rows[2].1 = REPO.replace("owner/repo", "other/repo");
    let (client, p) = peer(rows);
    assert!(matches!(
        client.inspect(
            &body_delivery(),
            &Mentions::new("codetether", ""),
            "codetether",
            || Ok(())
        ),
        Err(Error::Forbidden)
    ));
    p.join().unwrap();
}
