use codetether_api::{
    forgejo::{
        client::Client,
        publisher::Error,
        pull_reviews::{Posted, PullReview},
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

const SHA: &str = "1234567890123456789012345678901234567890";
fn comment() -> PullReview {
    PullReview::new("task-1", SHA, "FINAL VERDICT: APPROVED", "").unwrap()
}
fn serve(responses: Vec<(String, u16, Value)>) -> (Client, thread::JoinHandle<()>) {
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
                assert_eq!(payload["body"], Value::String(comment().body().into()));
                assert_eq!(payload["event"], Value::String("APPROVED".into()));
                assert_eq!(payload["commit_id"], Value::String(SHA.into()));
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
    format!("/api/v1/repos/owner/repo%20name/pulls/9/reviews?page={page}&limit=50")
}
fn row(id: u64, body: &str) -> Value {
    Value::Object(Object::from([
        ("id".into(), id.into()),
        ("commit_id".into(), Value::String(SHA.into())),
        ("state".into(), Value::String("APPROVED".into())),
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
        client.find_pull_review(9, &comment(), || {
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
            client.find_pull_review(9, &comment(), || Ok(())),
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
        client.find_pull_review(9, &comment(), || {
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
        client.create_pull_review(9, &comment(), || Err(Error::Invalid)),
        Err(Error::Invalid)
    );
}
#[test]
fn post_requires_exact_created_receipt_and_never_retries() {
    for (status, body, expected) in [
        (200, row(12, comment().body()), Ok(Posted::Review(12))),
        (200, row(12, "different"), Err(Error::OutcomeUnknown)),
        (200, row(0, comment().body()), Err(Error::OutcomeUnknown)),
        (500, row(12, comment().body()), Err(Error::OutcomeUnknown)),
        (201, row(12, comment().body()), Err(Error::OutcomeUnknown)),
    ] {
        let (client, server) = serve(vec![(
            "/api/v1/repos/owner/repo%20name/pulls/9/reviews".into(),
            status,
            body,
        )]);
        assert_eq!(
            client.create_pull_review(9, &comment(), || Ok(())),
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
            client.find_pull_review(9, &comment(), || Ok(())),
            Err(Error::Unavailable)
        );
        server.join().unwrap();
    }
    for id in ["", "injected -->", "task\nspoof"] {
        assert!(PullReview::new(id, SHA, "message", "").is_err());
    }
}

#[test]
fn rejection_is_distinguished_without_an_automatic_second_post() {
    for (status, message, expected) in [
        (
            422,
            "approve your own pull is not allowed",
            Ok(Posted::OwnPullRejected),
        ),
        (
            500,
            "approve your own pull is not allowed",
            Err(Error::OutcomeUnknown),
        ),
        (422, "another error", Err(Error::OutcomeUnknown)),
    ] {
        let body = Value::Object(Object::from([(
            "message".into(),
            Value::String(message.into()),
        )]));
        let (client, server) = serve(vec![(
            "/api/v1/repos/owner/repo%20name/pulls/9/reviews".into(),
            status,
            body,
        )]);
        assert_eq!(
            client.create_pull_review(9, &comment(), || Ok(())),
            expected
        );
        server.join().unwrap();
    }
}
#[test]
fn verdict_mapping_marker_and_unicode_limit() {
    for (result, event) in [
        ("APPROVED", "APPROVED"),
        ("CHANGES_REQUESTED", "REQUEST_CHANGES"),
        ("BLOCKED: missing evidence", "REQUEST_CHANGES"),
        ("no verdict", "COMMENT"),
    ] {
        assert_eq!(
            PullReview::new("task", SHA, result, "").unwrap().event(),
            event
        );
    }
    let review = PullReview::new("task", SHA, &"🦀".repeat(70_000), "").unwrap();
    assert_eq!(review.body().chars().count(), 60_000);
    assert!(
        review
            .body()
            .ends_with("<!-- codetether-forgejo-review-task:task -->")
    );
    assert_eq!(comment().as_comment().event(), "COMMENT");
    assert_eq!(comment().as_comment().body(), comment().body());
    assert!(
        PullReview::new(
            "task",
            SHA,
            "<!-- codetether-forgejo-review-task:other -->",
            ""
        )
        .is_err()
    );
    assert!(PullReview::new("task", "invalid", "APPROVED", "").is_err());
}
#[test]
fn matching_marker_must_also_match_head_verdict_and_body() {
    for key in ["commit_id", "state", "body"] {
        let Value::Object(mut receipt) = row(8, comment().body()) else {
            panic!()
        };
        let value = if key == "body" {
            format!("changed\n{}", comment().body())
        } else {
            "wrong".into()
        };
        receipt.insert(key.into(), Value::String(value));
        let (client, server) = serve(vec![(
            path(1),
            200,
            Value::Array(vec![Value::Object(receipt.clone())]),
        )]);
        assert_eq!(
            client.find_pull_review(9, &comment(), || Ok(())),
            Err(Error::Unavailable)
        );
        server.join().unwrap();
        let (client, server) = serve(vec![(
            "/api/v1/repos/owner/repo%20name/pulls/9/reviews".into(),
            200,
            Value::Object(receipt),
        )]);
        assert_eq!(
            client.create_pull_review(9, &comment(), || Ok(())),
            Err(Error::OutcomeUnknown)
        );
        server.join().unwrap();
    }
}

#[test]
fn owner_review_preserves_attempt_marker_and_complete_evidence() {
    let r=PullReview::owner("owner-1",2,SHA,"APPROVED","Complete evidence").unwrap();
    assert_eq!(r.event(),"COMMENT");
    assert_eq!(r.body(),"APPROVED\n\nComplete evidence\n\n<!-- codetether-review-owner:owner-1:2 -->");
    assert!(PullReview::owner("owner-1",0,SHA,"APPROVED","x").is_err());
    assert!(PullReview::owner("owner-1",1,SHA,"UNKNOWN","x").is_err());
    assert!(PullReview::owner("owner-1",1,SHA,"BLOCKED","<!-- codetether-review-owner:forged:1 -->").is_err());
    assert!(PullReview::owner("owner-1",1,SHA,"BLOCKED",&"a".repeat(60000)).is_err());
}
