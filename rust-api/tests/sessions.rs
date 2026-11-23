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

#[test]
fn logout_wins_in_either_order_relative_to_refresh_commit() {
    let server = support::Redis::start(None);
    let store = SessionStore::new(server.client());
    store
        .store(&session("before", "old-before"), &now())
        .unwrap();
    let ticket = store
        .begin_refresh("before", "synthetic-refresh", &now())
        .unwrap();
    store.delete("before", &now()).unwrap();
    assert!(matches!(
        store.finish_refresh(ticket, &session("before", "new-before"), &now()),
        Err(Error::Conflict)
    ));
    assert!(store.get("before", &now()).unwrap().is_none());
    assert!(store.by_token("new-before", &now()).unwrap().is_none());
    store.store(&session("after", "old-after"), &now()).unwrap();
    let ticket = store
        .begin_refresh("after", "synthetic-refresh", &now())
        .unwrap();
    store
        .finish_refresh(ticket, &session("after", "new-after"), &now())
        .unwrap();
    store.delete("after", &now()).unwrap();
    assert!(store.by_token("old-after", &now()).unwrap().is_none());
    assert!(store.by_token("new-after", &now()).unwrap().is_none());
}

#[test]
fn only_one_competing_refresh_commits_for_a_snapshot() {
    use std::sync::{Arc, Barrier};
    let server = support::Redis::start(None);
    let store = Arc::new(SessionStore::new(server.client()));
    store.store(&session("race", "old-race"), &now()).unwrap();
    let barrier = Arc::new(Barrier::new(8));
    let mut threads = Vec::new();
    for index in 0..8 {
        let ticket = store
            .begin_refresh("race", "synthetic-refresh", &now())
            .unwrap();
        let store = store.clone();
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            store.finish_refresh(ticket, &session("race", &format!("new-{index}")), &now())
        }));
    }
    let results: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(
        results
            .iter()
            .all(|result| matches!(result, Ok(()) | Err(Error::Conflict)))
    );
    assert!(store.by_token("old-race", &now()).unwrap().is_none());
    let current = store.get("race", &now()).unwrap().unwrap();
    assert_eq!(
        store
            .by_token(current.access_token(), &now())
            .unwrap()
            .unwrap()
            .id(),
        "race"
    );
}

#[test]
fn refresh_preserves_identity_and_accepts_an_expired_access_token_snapshot() {
    let server = support::Redis::start(None);
    let store = SessionStore::new(server.client());
    store
        .store(&session("identity", "old-identity"), &now())
        .unwrap();
    assert!(
        store
            .begin_refresh("identity", "wrong-refresh", &now())
            .is_err()
    );
    // An expired access token does not imply an expired refresh token.
    assert!(
        store
            .begin_refresh(
                "identity",
                "synthetic-refresh",
                &time("2026-11-22T14:00:00")
            )
            .is_ok()
    );
    let ticket = store
        .begin_refresh("identity", "synthetic-refresh", &now())
        .unwrap();
    let Value::Object(mut fields) = session("identity", "new-identity").public_value() else {
        panic!()
    };
    fields.insert("user_id".into(), Value::String("different-user".into()));
    fields.insert("access_token".into(), Value::String("new-identity".into()));
    let changed_identity = Session::from_stored(Value::Object(fields), &now()).unwrap();
    assert!(matches!(
        store.finish_refresh(ticket, &changed_identity, &now()),
        Err(Error::InvalidRecord)
    ));
    assert_eq!(
        store
            .get("identity", &now())
            .unwrap()
            .unwrap()
            .access_token(),
        "old-identity"
    );
}

#[test]
fn owner_listing_excludes_other_tenants_expired_sessions_and_secrets() {
    let server=support::Redis::start(None);
    let store=SessionStore::new(server.client());
    let make=|id:&str,user:&str,tenant:&str,expires:&str| {
        let mut value=match session(id,"synthetic-secret").public_value(){Value::Object(v)=>v,_=>unreachable!()};
        value.insert("access_token".into(),Value::String(format!("secret-{id}")));
        value.insert("user_id".into(),Value::String(user.into()));
        value.insert("tenant_id".into(),Value::String(tenant.into()));
        value.insert("expires_at".into(),Value::String(expires.into()));
        Session::from_stored(Value::Object(value),&now()).unwrap()
    };
    for (id,user,tenant,expires) in [("owned","user","tenant","2026-11-22T13:00:00"),("other","other","tenant","2026-11-22T13:00:00"),("foreign","user","foreign","2026-11-22T13:00:00"),("expired","user","tenant","2026-11-22T11:00:00")] {
        store.store(&make(id,user,tenant,expires),&now()).unwrap();
    }
    let listed=store.for_owner("user","tenant",&now()).unwrap();
    assert_eq!(listed.len(),1);assert_eq!(listed[0].id(),"owned");
    assert!(!json::encode(&listed[0].public_value()).contains("secret"));
    assert!(store.for_owner("user","missing",&now()).unwrap().is_empty());
    store.delete("owned",&now()).unwrap();assert!(store.for_owner("user","tenant",&now()).unwrap().is_empty());
    server.client().command(&[b"SET",b"kc:session:corrupt",b"bad-record"]).unwrap();
    assert!(store.for_owner("user","tenant",&now()).is_err());
}

#[test]
fn owner_checked_revocation_rejects_concurrent_replacement() {
    let server=support::Redis::start(None);
    let store=SessionStore::new(server.client());
    let owned=|token:&str| {
        let Value::Object(mut value)=session("owned",token).public_value()else{unreachable!()};
        value.insert("access_token".into(),Value::String(token.into()));
        value.insert("refresh_token".into(),Value::String("provider-refresh".into()));
        value.insert("tenant_id".into(),Value::String("tenant".into()));
        Session::from_stored(Value::Object(value),&now()).unwrap()
    };
    store.store(&owned("old"),&now()).unwrap();
    assert!(store.delete_owned("owned","foreign-user","tenant",&now(),||panic!("must not authorize foreign owner")).unwrap().is_none());
    assert!(store.delete_owned("owned","user","foreign-tenant",&now(),||panic!("must not authorize foreign tenant")).unwrap().is_none());
    assert!(matches!(store.delete_owned("owned","user","tenant",&now(),||false),Err(Error::Conflict)));
    assert!(store.by_token("old",&now()).unwrap().is_some());
    let result=store.delete_owned("owned","user","tenant",&now(),|| {
        store.store(&owned("new"),&now()).unwrap();
        true
    });
    assert!(matches!(result,Err(Error::Conflict)));
    assert!(store.by_token("new",&now()).unwrap().is_some());
    assert!(store.by_token("old",&now()).unwrap().is_none());
    // Expired access sessions may still carry a refresh token needing revocation.
    let expired=time("2026-11-22T14:00:00");
    let removed=store.delete_owned("owned","user","tenant",&expired,||true).unwrap().unwrap();
    assert_eq!(removed.refresh_token(),Some("provider-refresh"));
    assert!(store.by_token("new",&now()).unwrap().is_none());
    assert!(store.delete_owned("owned","user","tenant",&now(),||true).unwrap().is_none());
}

#[test]
fn provider_revocation_ticket_cannot_remove_a_replacement_session() {
    let server=support::Redis::start(None);let store=SessionStore::new(server.client());
    let owned=|token:&str| {
        let Value::Object(mut value)=session("one",token).public_value()else{unreachable!()};
        value.insert("access_token".into(),Value::String(token.into()));
        value.insert("tenant_id".into(),Value::String("tenant".into()));
        Session::from_stored(Value::Object(value),&now()).unwrap()
    };
    store.store(&owned("before"),&now()).unwrap();
    assert!(store.begin_revocation("one","other","tenant",&now()).unwrap().is_none());
    let ticket=store.begin_revocation("one","user","tenant",&now()).unwrap().unwrap();
    assert_eq!(ticket.session().access_token(),"before");
    store.store(&owned("after"),&now()).unwrap();
    assert!(matches!(store.finish_revocation(ticket),Err(Error::Conflict)));
    assert!(store.by_token("after",&now()).unwrap().is_some());
    let ticket=store.begin_revocation("one","user","tenant",&now()).unwrap().unwrap();
    store.finish_revocation(ticket).unwrap();
    assert!(store.by_token("after",&now()).unwrap().is_none());
}

#[test]
fn refresh_lookup_requires_one_session_and_keeps_the_observed_snapshot() {
    let server=support::Redis::start(None);let store=SessionStore::new(server.client());
    store.store(&session("one","before"),&now()).unwrap();
    let ticket=store.begin_refresh_token("synthetic-refresh",&now()).unwrap();
    assert_eq!(ticket.session().id(),"one");
    store.delete("one",&now()).unwrap();
    assert!(matches!(store.finish_refresh(ticket,&session("one","after"),&now()),Err(Error::Conflict)));
    store.store(&session("one","one-access"),&now()).unwrap();
    store.store(&session("two","two-access"),&now()).unwrap();
    assert!(matches!(store.begin_refresh_token("synthetic-refresh",&now()),Err(Error::Conflict)));
    assert!(matches!(store.begin_refresh_token("unknown",&now()),Err(Error::Conflict)));
}

#[test]
fn creating_login_never_replaces_a_session_or_token_owner() {
    let server = support::Redis::start(None);
    let store = SessionStore::new(server.client());
    store.create(&session("one", "original"), &now()).unwrap();
    assert_eq!(store.create(&session("one", "replacement"), &now()), Err(Error::Conflict));
    assert_eq!(store.create(&session("two", "original"), &now()), Err(Error::Conflict));
    assert_eq!(store.get("one", &now()).unwrap().unwrap().access_token(), "original");
    assert!(store.get("two", &now()).unwrap().is_none());
    assert!(store.by_token("replacement", &now()).unwrap().is_none());
    assert_eq!(store.create(&session("expired", "expired-token"), &time("2027-01-01T00:00:00")), Err(Error::InvalidRecord));
}
