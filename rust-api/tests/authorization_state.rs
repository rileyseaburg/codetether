#![cfg(unix)]
#[path = "support/redis.rs"]
mod support;
use codetether_api::{
    identity::keycloak_code,
    redis::Reply,
    sessions::authorization::{Config, Error, Store},
};
fn config() -> Config<'static> {
    Config {
        issuer: "https://auth.example/realms/test",
        realm: "test",
        client_id: "client",
        redirect_uri: "https://app.example/callback",
    }
}
#[test]
fn state_survives_restart_and_requires_binding_before_single_use() {
    let mut redis = support::Redis::start(None);
    let store = Store::new(redis.client());
    let pending = store.begin(config()).unwrap();
    let other = store.begin(config()).unwrap();
    assert_ne!(pending.state, pending.binding);
    assert_ne!(pending.state, other.state);
    assert_eq!(pending.state.len(), 43);
    assert!(matches!(
        store.consume(&pending.state, &other.binding),
        Err(Error::Missing)
    ));
    redis.restart();
    let store = Store::new(redis.client());
    let saved = store.consume(&pending.state, &pending.binding).unwrap();
    assert_eq!(saved.issuer, config().issuer);
    assert_eq!(saved.redirect_uri, config().redirect_uri);
    assert_eq!(saved.nonce, pending.nonce);
    assert_eq!(
        keycloak_code::challenge(&saved.verifier).unwrap(),
        pending.challenge
    );
    assert!(matches!(
        store.consume(&pending.state, &pending.binding),
        Err(Error::Missing)
    ));
}
#[test]
fn concurrent_callbacks_can_consume_only_once() {
    let redis = support::Redis::start(None);
    let pending = Store::new(redis.client()).begin(config()).unwrap();
    std::thread::scope(|scope| {
        let a =
            scope.spawn(|| Store::new(redis.client()).consume(&pending.state, &pending.binding));
        let b =
            scope.spawn(|| Store::new(redis.client()).consume(&pending.state, &pending.binding));
        assert_eq!(
            usize::from(a.join().unwrap().is_ok()) + usize::from(b.join().unwrap().is_ok()),
            1
        );
    });
}
#[test]
fn short_lived_records_do_not_store_raw_state_or_binding() {
    let redis = support::Redis::start(None);
    let store = Store::new(redis.client());
    let pending = store.begin(config()).unwrap();
    let Reply::Array(Some(keys)) = redis
        .client()
        .command(&[b"KEYS", b"ct:oidc:state:*"])
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(keys.len(), 1);
    let Reply::Bulk(Some(key)) = &keys[0] else {
        panic!()
    };
    assert!(!String::from_utf8_lossy(key).contains(&pending.state));
    let Reply::Integer(ttl) = redis.client().command(&[b"TTL", key]).unwrap() else {
        panic!()
    };
    assert!((590..=600).contains(&ttl));
    let Reply::Bulk(Some(raw)) = redis.client().command(&[b"GET", key]).unwrap() else {
        panic!()
    };
    let raw = String::from_utf8(raw).unwrap();
    assert!(!raw.contains(&pending.state));
    assert!(!raw.contains(&pending.binding));
    redis.client().command(&[b"EXPIRE", key, b"0"]).unwrap();
    assert!(matches!(
        store.consume(&pending.state, &pending.binding),
        Err(Error::Missing)
    ));
    assert!(matches!(
        store.consume("bad", &pending.binding),
        Err(Error::Invalid)
    ));
}
#[test]
fn untrusted_configuration_cannot_create_state() {
    let redis = support::Redis::start(None);
    let store = Store::new(redis.client());
    for issuer in [
        "http://auth.example/realms/test",
        "https://user@auth.example/realms/test",
        "https://auth.example/realms/other",
        "https://auth.example/?injected=1/realms/test",
    ] {
        assert!(matches!(
            store.begin(Config { issuer, ..config() }),
            Err(Error::Invalid)
        ));
    }
    assert!(matches!(
        store.begin(Config {
            redirect_uri: "https://app.example/#fragment",
            ..config()
        }),
        Err(Error::Invalid)
    ));
}
