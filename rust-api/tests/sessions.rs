#![cfg(unix)]
#[path = "support/redis.rs"]
mod support;
use codetether_api::{
    json::{self, Value},
    redis::Reply,
    sessions::{Error, Session, SessionStore},
    timestamp::Timestamp,
};
fn time(value: &str) -> Timestamp {
    Timestamp::from_value(&Value::String(value.into())).unwrap()
}
fn now() -> Timestamp {
    time("2026-11-22T12:00:00")
}
fn session(id: &str, token: &str) -> Session {
    Session::from_stored(json::parse(&format!(r#"{{"user_id":"user","email":"user@example.test","username":"test","name":"Test","session_id":"{id}","access_token":"{token}","refresh_token":"synthetic-refresh","expires_at":"2026-11-22T13:00:00","unrecognized_secret":"must-not-escape"}}"#)).unwrap(), &now()).unwrap()
}
#[test]
fn public_metadata_omits_tokens_and_expiry_boundary_is_exclusive() {
    let record = session("one", "synthetic-access");
    let public = json::encode(&record.public_value());
    assert!(!public.contains("synthetic-access"));
    assert!(!public.contains("synthetic-refresh"));
    assert!(!public.contains("must-not-escape"));
    assert!(
        record
            .valid_at(&time("2026-11-22T12:59:59.999999"))
            .unwrap()
    );
    assert!(!record.valid_at(&time("2026-11-22T13:00:00")).unwrap());
    assert!(!record.valid_at(&time("2027-01-01T00:00:00")).unwrap());
    assert!(record.valid_at(&time("2026-11-22T12:00:00Z")).is_err());
}
#[test]
fn sessions_persist_rotate_and_revoke_with_their_token_index() {
    let mut server = support::Redis::start(None);
    let store = SessionStore::new(server.client());
    store.store(&session("one", "old"), &now()).unwrap();
    assert_eq!(store.by_token("old", &now()).unwrap().unwrap().id(), "one");
    server.restart();
    let store = SessionStore::new(server.client());
    assert_eq!(
        store.get("one", &now()).unwrap().unwrap().access_token(),
        "old"
    );
    let ttl = server
        .client()
        .command(&[b"TTL", b"kc:session:one"])
        .unwrap();
    assert!(matches!(ttl, Reply::Integer(n) if n > 86000 && n <= 86400));
    store.store(&session("one", "new"), &now()).unwrap();
    assert!(store.by_token("old", &now()).unwrap().is_none());
    // A stale index from a legacy writer must not authenticate the rotated token.
    server
        .client()
        .command(&[b"SET", b"kc:session:token:old", b"one"])
        .unwrap();
    assert!(store.by_token("old", &now()).unwrap().is_none());
    assert!(
        store
            .by_token("new", &time("2026-11-22T13:00:00"))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .delete("one", &now())
            .unwrap()
            .unwrap()
            .refresh_token(),
        Some("synthetic-refresh")
    );
    assert!(store.get("one", &now()).unwrap().is_none());
    assert!(store.by_token("new", &now()).unwrap().is_none());
    assert!(store.delete("one", &now()).unwrap().is_none());
}
#[test]
fn index_collisions_and_wrong_types_do_not_replace_existing_sessions() {
    let server = support::Redis::start(None);
    let store = SessionStore::new(server.client());
    store.store(&session("one", "shared"), &now()).unwrap();
    assert!(matches!(
        store.store(&session("two", "shared"), &now()),
        Err(Error::Conflict)
    ));
    assert!(store.get("two", &now()).unwrap().is_none());
    server
        .client()
        .command(&[b"HSET", b"kc:session:token:bad", b"field", b"value"])
        .unwrap();
    assert!(store.store(&session("one", "bad"), &now()).is_err());
    assert_eq!(
        store.get("one", &now()).unwrap().unwrap().access_token(),
        "shared"
    );
    assert_eq!(
        store.by_token("shared", &now()).unwrap().unwrap().id(),
        "one"
    );
}

#[test]
fn public_session_shape_matches_python_reference() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/sessions.json")).unwrap() else {
        panic!()
    };
    assert_eq!(cases.len(), 6);
    for case in cases {
        let Value::Object(case) = case else { panic!() };
        let session = Session::from_stored(case["input"].clone(), &now()).unwrap();
        assert_eq!(session.public_value(), case["expected"]);
    }
}
