use codetether_api::{
    conversations::{
        message_write::CommitError,
        worker_sync::{BatchFailure, CacheResults, SyncError, Synced, SyncedWithUsage},
        worker_sync_http::{self, Body, InvalidBody},
    },
    json,
};
#[test]
fn sync_body_requires_worker_and_object_messages() {
    let body =
        Body::parse(br#"{"worker_id":"worker","messages":[{"id":"m"}],"extra":true}"#).unwrap();
    assert_eq!(body.worker_id, "worker");
    assert_eq!(body.messages.len(), 1);
    for bytes in [
        b"{}".as_slice(),
        br#"{"worker_id":"","messages":[]}"#,
        br#"{"worker_id":"w","messages":[null]}"#,
        br#"{"worker_id":"w","messages":{}}"#,
        b"[]",
    ] {
        assert!(Body::parse(bytes).is_err());
    }
    assert!(matches!(
        Body::parse(&vec![b' '; 1024 * 1024 + 1]),
        Err(InvalidBody::Limit)
    ));
}
#[test]
fn success_preserves_legacy_body_and_exposes_degradation_counts() {
    let result = SyncedWithUsage {
        sync: Synced {
            committed: 2,
            caches: CacheResults {
                memory: None,
                redis: Some(Err(codetether_api::conversations::history::Error::Limit)),
            },
        },
        usage: vec![
            None,
            Some(Err(codetether_api::billing::usage::Error::Unavailable)),
        ],
    };
    let response = worker_sync_http::response(Ok(&result));
    assert_eq!(response.status, 200);
    assert_eq!(
        json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),
        json::parse(r#"{"success":true,"messages_count":2}"#).unwrap()
    );
    assert!(
        response
            .headers
            .contains(&("X-CodeTether-Cache-Errors".into(), "1".into()))
    );
    assert!(
        response
            .headers
            .contains(&("X-CodeTether-Usage-Errors".into(), "1".into()))
    );
}
#[test]
fn partial_or_uncertain_write_is_never_success() {
    for (error, status) in [
        (CommitError::Denied, 403),
        (CommitError::Unavailable, 503),
        (CommitError::OutcomeUnknown, 503),
    ] {
        let response = worker_sync_http::response(Err(SyncError::Persistence(BatchFailure {
            committed: 2,
            error,
        })));
        assert_eq!(response.status, status);
        let body = String::from_utf8(response.body).unwrap();
        assert!(body.contains("\"success\":false"));
        assert!(body.contains("\"committed_messages\":2"));
        assert_eq!(
            body.contains("\"outcome_unknown\":true"),
            error == CommitError::OutcomeUnknown
        );
    }
}
