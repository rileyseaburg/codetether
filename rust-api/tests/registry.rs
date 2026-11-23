#![cfg(unix)]
#[path = "support/redis.rs"]
mod support;
use codetether_api::{
    broker::Broker,
    json::{self, Value},
    redis::Error as RedisError,
    registry::{Error, Registry},
    timestamp::Timestamp,
};
use std::time::Duration;
fn now() -> Timestamp {
    Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap()
}
fn card() -> Value {
    json::parse(r#"{"name":"reviewer:machine:1","description":"Review code","url":"https://example.test","capabilities":{"streaming":true},"extension":{"retain":true}}"#).unwrap()
}
fn current_card(name: &str) -> Value {
    let Value::Object(mut card) = json::parse(r#"{"description":"Review code","version":"2.0","supportedInterfaces":[{"url":"https://example.test/a2a","protocolBinding":"JSONRPC","protocolVersion":"1.0","tenant":"tenant"}],"capabilities":{"streaming":true},"defaultInputModes":["text/plain"],"defaultOutputModes":["text/plain"],"skills":[]}"#).unwrap() else { panic!() };
    card.insert("name".into(), Value::String(name.into()));
    Value::Object(card)
}
#[test]
fn registration_retains_cards_and_publishes_after_index_updates() {
    let mut redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    let broker = Broker::new(redis.client());
    let mut events = broker.subscribe_all().unwrap();
    registry
        .register(&card(), None, None, &["provider:model".into()], &now())
        .unwrap();
    let event = events.receive(Duration::from_secs(1)).unwrap().unwrap();
    assert_eq!(event.kind, "agent.registered");
    assert_eq!(registry.candidates(None).unwrap(), ["reviewer:machine:1"]);
    assert_eq!(
        registry.candidates(Some("reviewer")).unwrap(),
        ["reviewer:machine:1"]
    );
    redis.restart();
    let record = registry.get("reviewer:machine:1").unwrap().unwrap();
    assert_eq!(json::parse(&record.fields["card"]).unwrap(), card());
    assert_eq!(record.fields["instance_id"], "machine:1");
    assert_eq!(record.fields["status"], "active");
    assert_eq!(record.fields["models_supported"], r#"["provider:model"]"#);
}
#[test]
fn role_changes_unregister_and_heartbeat_keep_indexes_consistent() {
    let redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    registry.register(&card(), None, None, &[], &now()).unwrap();
    redis
        .client()
        .command(&[
            b"HSET",
            b"agents:reviewer:machine:1",
            b"future_field",
            b"preserved",
        ])
        .unwrap();
    registry
        .register(&card(), Some("editor"), Some("new-instance"), &[], &now())
        .unwrap();
    assert!(registry.candidates(Some("reviewer")).unwrap().is_empty());
    assert_eq!(
        registry.candidates(Some("editor")).unwrap(),
        ["reviewer:machine:1"]
    );
    assert_eq!(
        registry.get("reviewer:machine:1").unwrap().unwrap().fields["future_field"],
        "preserved"
    );
    registry.unregister("reviewer:machine:1", &now()).unwrap();
    assert!(registry.candidates(None).unwrap().is_empty());
    assert!(registry.candidates(Some("editor")).unwrap().is_empty());
    assert!(registry.heartbeat("reviewer:machine:1", &now()).unwrap());
    assert_eq!(
        registry.get("reviewer:machine:1").unwrap().unwrap().fields["status"],
        "inactive"
    );
    assert!(!registry.heartbeat("unknown", &now()).unwrap());
    assert!(registry.get("unknown").unwrap().is_none());
}
#[test]
fn wrong_type_preflight_prevents_partial_registration_and_events() {
    let redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    registry.register(&card(), None, None, &[], &now()).unwrap();
    redis
        .client()
        .command(&[b"SET", b"agents:role:broken", b"wrong type"])
        .unwrap();
    let mut events = Broker::new(redis.client()).subscribe_all().unwrap();
    assert!(matches!(
        registry.register(&card(), Some("broken"), None, &[], &now()),
        Err(Error::Redis(RedisError::WrongType))
    ));
    assert_eq!(
        registry.get("reviewer:machine:1").unwrap().unwrap().fields["role"],
        "reviewer"
    );
    assert_eq!(
        registry.candidates(Some("reviewer")).unwrap(),
        ["reviewer:machine:1"]
    );
    assert!(events.receive(Duration::from_millis(10)).unwrap().is_none());
}
#[test]
fn reserved_names_and_bad_cards_are_rejected_without_writes() {
    let redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    for bad in [
        Value::Null,
        json::parse(r#"{"name":"registry"}"#).unwrap(),
        json::parse(r#"{"name":"role:editor"}"#).unwrap(),
    ] {
        assert_eq!(
            registry.register(&bad, None, None, &[], &now()),
            Err(Error::InvalidRecord)
        );
    }
    assert!(registry.candidates(None).unwrap().is_empty());
}

fn at(text: &str) -> Timestamp {
    Timestamp::from_value(&Value::String(text.into())).unwrap()
}
#[test]
fn discovery_age_boundary_future_clock_and_invalid_dates_match_legacy_filter() {
    let redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    registry.register(&card(), None, None, &[], &now()).unwrap();
    for (seen, expected_stale) in [
        ("2026-11-22T11:58:00", false),
        ("2026-11-22T11:57:59.999999", true),
        ("2026-11-22T12:01:00", false),
        ("invalid", false),
        ("2026-11-22T11:00:00+00:00", false),
    ] {
        redis
            .client()
            .command(&[
                b"HSET",
                b"agents:reviewer:machine:1",
                b"last_seen",
                seen.as_bytes(),
            ])
            .unwrap();
        let snapshot = registry.scan(120, &now()).unwrap();
        assert_eq!(snapshot.stale.len(), usize::from(expected_stale), "{seen}");
        assert_eq!(snapshot.live.len(), usize::from(!expected_stale), "{seen}");
        assert_eq!(registry.scan(0, &now()).unwrap().live.len(), 1);
    }
    redis
        .client()
        .command(&[b"HDEL", b"agents:reviewer:machine:1", b"last_seen"])
        .unwrap();
    assert_eq!(registry.scan(120, &now()).unwrap().live.len(), 1);
}
#[test]
fn stale_cleanup_does_not_remove_a_new_heartbeat_or_registration() {
    let redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    let old = at("2026-11-22T11:00:00");
    registry.register(&card(), None, None, &[], &old).unwrap();
    let stale = registry.scan(120, &now()).unwrap().stale.pop().unwrap();
    registry.heartbeat("reviewer:machine:1", &now()).unwrap();
    assert!(!registry.cleanup_stale(stale, &now()).unwrap());
    assert_eq!(registry.candidates(None).unwrap().len(), 1);
    registry.register(&card(), None, None, &[], &old).unwrap();
    let stale = registry.scan(120, &now()).unwrap().stale.pop().unwrap();
    registry
        .register(&card(), Some("changed-role"), None, &[], &old)
        .unwrap();
    assert!(!registry.cleanup_stale(stale, &now()).unwrap());
    assert_eq!(registry.candidates(Some("changed-role")).unwrap().len(), 1);
    let stale = registry.scan(120, &now()).unwrap().stale.pop().unwrap();
    assert!(registry.cleanup_stale(stale, &now()).unwrap());
    assert!(registry.candidates(None).unwrap().is_empty());
    assert!(
        registry
            .candidates(Some("changed-role"))
            .unwrap()
            .is_empty()
    );
    let record = registry.get("reviewer:machine:1").unwrap().unwrap();
    assert_eq!(record.fields["status"], "stale");
    assert_eq!(record.fields["stale_at"], now().isoformat());
    assert!(record.fields.contains_key("card"));
}
#[test]
fn missing_hash_cleanup_checks_for_reregistration_and_preflights_indexes() {
    let redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    redis
        .client()
        .command(&[b"SADD", b"agents:registry", b"reviewer:machine:1"])
        .unwrap();
    let stale = registry.scan(0, &now()).unwrap().stale.pop().unwrap();
    registry.register(&card(), None, None, &[], &now()).unwrap();
    assert!(!registry.cleanup_stale(stale, &now()).unwrap());
    redis
        .client()
        .command(&[b"DEL", b"agents:reviewer:machine:1"])
        .unwrap();
    let stale = registry.scan(0, &now()).unwrap().stale.pop().unwrap();
    redis
        .client()
        .command(&[b"SET", b"agents:role:reviewer", b"invalid"])
        .unwrap();
    assert!(matches!(
        registry.cleanup_stale(stale, &now()),
        Err(Error::Redis(RedisError::WrongType))
    ));
    assert_eq!(registry.candidates(None).unwrap().len(), 1);
    redis
        .client()
        .command(&[b"DEL", b"agents:role:reviewer"])
        .unwrap();
    let stale = registry.scan(0, &now()).unwrap().stale.pop().unwrap();
    assert!(registry.cleanup_stale(stale, &now()).unwrap());
    assert!(registry.candidates(None).unwrap().is_empty());
}
#[test]
fn naive_elapsed_time_handles_calendar_boundaries_exactly() {
    for (end, start, micros) in [
        (
            "2024-03-01T00:00:00",
            "2024-02-28T00:00:00",
            172_800_000_000,
        ),
        ("2100-03-01T00:00:00", "2100-02-28T00:00:00", 86_400_000_000),
        ("2000-01-01T00:00:00", "1999-12-31T23:59:59.999999", 1),
        (
            "0001-01-01T00:00:00",
            "0001-01-02T00:00:00",
            -86_400_000_000,
        ),
    ] {
        assert_eq!(at(end).elapsed_naive_micros(&at(start)).unwrap(), micros);
    }
    assert!(
        at("2026-11-22T00:00:00Z")
            .elapsed_naive_micros(&now())
            .is_err()
    );
}

#[test]
fn validated_discovery_enriches_cards_filters_roles_and_cleans_stale_records() {
    use codetether_api::protocol::v1::{AgentCard, WireModel};
    let redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    let card = AgentCard::from_value(&current_card("reviewer:machine:1")).unwrap();
    registry
        .register_card(&card, None, None, &["provider:model".into()], &now())
        .unwrap();
    assert_eq!(registry.get_card(card.name()).unwrap().unwrap(), card);
    let Value::Object(mut expected) = json::parse(r#"{"name":"reviewer:machine:1","role":"reviewer","instance_id":"machine:1","models_supported":["provider:model"],"last_seen":"2026-11-22T12:00:00"}"#).unwrap() else { panic!() };
    expected.insert("card".into(), card.to_value());
    let expected = Value::Object(expected);
    assert_eq!(
        registry.discover(120, false, &now()).unwrap(),
        std::slice::from_ref(&expected)
    );
    assert_eq!(
        registry.discover_by_role("reviewer", &now()).unwrap(),
        [expected]
    );
    assert!(
        registry
            .discover_by_role("other", &now())
            .unwrap()
            .is_empty()
    );
    // A malformed card remains stored but is never exposed as a valid agent.
    redis
        .client()
        .command(&[b"HSET", b"agents:reviewer:machine:1", b"card", b"{}"])
        .unwrap();
    assert!(registry.discover(120, false, &now()).unwrap().is_empty());
    assert!(registry.get_card(card.name()).unwrap().is_none());
    registry
        .register_card(&card, None, None, &[], &at("2026-11-22T11:00:00"))
        .unwrap();
    assert!(registry.discover(120, false, &now()).unwrap().is_empty());
    assert_eq!(registry.candidates(None).unwrap().len(), 1);
    assert!(registry.discover(120, true, &now()).unwrap().is_empty());
    assert!(registry.candidates(None).unwrap().is_empty());
}

#[test]
fn discovery_honors_explicit_plain_name_role_and_null_metadata() {
    use codetether_api::protocol::v1::{AgentCard, WireModel};
    let redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    let card = AgentCard::from_value(&current_card("plain")).unwrap();
    registry
        .register_card(&card, Some("explicit"), None, &[], &now())
        .unwrap();
    redis
        .client()
        .command(&[
            b"HSET",
            b"agents:plain",
            b"last_seen",
            b"invalid",
            b"models_supported",
            b"invalid",
        ])
        .unwrap();
    let result = registry.discover(120, false, &now()).unwrap();
    let Value::Object(agent) = &result[0] else {
        panic!()
    };
    assert_eq!(agent["role"], Value::String("explicit".into()));
    assert_eq!(agent["last_seen"], Value::Null);
    assert_eq!(agent["models_supported"], Value::Null);
    assert_eq!(
        registry.discover_by_role("explicit", &now()).unwrap().len(),
        1
    );
}

#[test]
fn discovery_does_not_advertise_legacy_or_misnamed_cards_as_current() {
    let redis = support::Redis::start(None);
    let registry = Registry::new(redis.client());
    let legacy = card();
    registry.register(&legacy, None, None, &[], &now()).unwrap();
    assert!(registry.discover(120, false, &now()).unwrap().is_empty());
    assert!(registry.get_card("reviewer:machine:1").unwrap().is_none());
    let stored = registry.get("reviewer:machine:1").unwrap().unwrap();
    assert_eq!(json::parse(&stored.fields["card"]).unwrap(), legacy);
    let wrong = json::encode(&current_card("different"));
    redis
        .client()
        .command(&[
            b"HSET",
            b"agents:reviewer:machine:1",
            b"card",
            wrong.as_bytes(),
        ])
        .unwrap();
    assert!(registry.discover(120, false, &now()).unwrap().is_empty());
    assert!(registry.get_card("reviewer:machine:1").unwrap().is_none());
}

#[test]
fn tenant_records_roles_heartbeats_and_events_are_disjoint_from_each_other_and_legacy() {
    let redis = support::Redis::start(None);
    let a = Registry::for_tenant(redis.client(), "tenant:a").unwrap();
    let b = Registry::for_tenant(redis.client(), "tenant:b").unwrap();
    let legacy = Registry::new(redis.client());
    let mut a_events = redis.client().subscribe(&a.event_channel()).unwrap();
    let mut b_events = redis.client().subscribe(&b.event_channel()).unwrap();
    let mut global_events = redis.client().subscribe(&legacy.event_channel()).unwrap();
    let name = "reviewer:machine:1";
    a.register(&current_card(name), Some("reviewer"), None, &[], &now())
        .unwrap();
    assert!(a_events.receive(Duration::from_secs(1)).unwrap().is_some());
    assert!(
        b_events
            .receive(Duration::from_millis(10))
            .unwrap()
            .is_none()
    );
    assert!(
        global_events
            .receive(Duration::from_millis(10))
            .unwrap()
            .is_none()
    );
    assert!(b.get(name).unwrap().is_none());
    assert!(legacy.get(name).unwrap().is_none());
    assert!(!b.heartbeat(name, &now()).unwrap());
    assert!(b.candidates(None).unwrap().is_empty());
    b.register(&current_card(name), Some("editor"), None, &[], &now())
        .unwrap();
    assert!(b_events.receive(Duration::from_secs(1)).unwrap().is_some());
    assert!(
        a_events
            .receive(Duration::from_millis(10))
            .unwrap()
            .is_none()
    );
    assert_eq!(a.candidates(Some("reviewer")).unwrap(), [name]);
    assert!(a.candidates(Some("editor")).unwrap().is_empty());
    assert_eq!(b.candidates(Some("editor")).unwrap(), [name]);
    assert!(b.candidates(Some("reviewer")).unwrap().is_empty());
    legacy
        .register(&current_card(name), Some("legacy"), None, &[], &now())
        .unwrap();
    assert!(
        global_events
            .receive(Duration::from_secs(1))
            .unwrap()
            .is_some()
    );
    assert!(
        a_events
            .receive(Duration::from_millis(10))
            .unwrap()
            .is_none()
    );
    assert!(
        b_events
            .receive(Duration::from_millis(10))
            .unwrap()
            .is_none()
    );
    a.unregister(name, &now()).unwrap();
    assert!(a.candidates(None).unwrap().is_empty());
    assert_eq!(b.discover(120, false, &now()).unwrap().len(), 1);
    assert_eq!(legacy.discover(120, false, &now()).unwrap().len(), 1);
    assert_eq!(b.get(name).unwrap().unwrap().fields["status"], "active");
}

#[test]
fn tenant_cleanup_evidence_cannot_cross_scopes_and_new_heartbeats_win() {
    let redis = support::Redis::start(None);
    let a = Registry::for_tenant(redis.client(), "a").unwrap();
    let b = Registry::for_tenant(redis.client(), "b").unwrap();
    let name = "reviewer:machine:1";
    let old = at("2026-11-22T11:00:00");
    for registry in [&a, &b] {
        registry
            .register(&current_card(name), None, None, &[], &old)
            .unwrap();
    }
    let evidence = a.scan(120, &now()).unwrap().stale.pop().unwrap();
    assert_eq!(b.cleanup_stale(evidence, &now()), Err(Error::InvalidRecord));
    assert_eq!(b.candidates(None).unwrap(), [name]);
    let evidence = a.scan(120, &now()).unwrap().stale.pop().unwrap();
    a.heartbeat(name, &now()).unwrap();
    assert!(!a.cleanup_stale(evidence, &now()).unwrap());
    let evidence = b.scan(120, &now()).unwrap().stale.pop().unwrap();
    assert!(b.cleanup_stale(evidence, &now()).unwrap());
    assert!(b.candidates(None).unwrap().is_empty());
    assert!(b.candidates(Some("reviewer")).unwrap().is_empty());
    assert_eq!(a.discover(120, false, &now()).unwrap().len(), 1);
}

#[test]
fn tenant_namespaces_are_stable_and_do_not_collide_on_delimiters_or_unicode() {
    let mut redis = support::Redis::start(None);
    let tenants = ["a", "61", "a:role:reviewer", "a:registry", "é", "e\u{301}"];
    let mut channels = std::collections::BTreeSet::new();
    for tenant in tenants {
        let registry = Registry::for_tenant(redis.client(), tenant).unwrap();
        assert!(channels.insert(registry.event_channel()));
        assert!(registry.candidates(None).unwrap().is_empty());
        registry
            .register(&current_card("same"), None, None, &[tenant.into()], &now())
            .unwrap();
    }
    redis.restart();
    for tenant in tenants {
        let registry = Registry::for_tenant(redis.client(), tenant).unwrap();
        let record = registry.get("same").unwrap().unwrap();
        assert_eq!(
            json::parse(&record.fields["models_supported"]).unwrap(),
            Value::Array(vec![Value::String(tenant.into())])
        );
    }
    for tenant in ["", " ", "bad\nvalue"] {
        assert!(matches!(
            Registry::for_tenant(redis.client(), tenant),
            Err(Error::InvalidRecord)
        ));
    }
    assert!(matches!(
        Registry::for_tenant(redis.client(), &"x".repeat(513)),
        Err(Error::InvalidRecord)
    ));
    assert!(
        Registry::new(redis.client())
            .candidates(None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn bounded_discovery_rejects_large_indexes_before_cleanup() {
    let redis=support::Redis::start(None);
    let registry=Registry::for_tenant(redis.client(),"bounded").unwrap();
    let old=at("2020-01-01T00:00:00");
    for name in ["first","second"] {registry.register(&current_card(name),None,None,&[],&old).unwrap();}
    assert!(matches!(registry.discover_bounded(120,true,&now(),1),Err(Error::InvalidRecord)));
    assert_eq!(registry.candidates(None).unwrap(),["first","second"]);
    assert!(registry.discover_bounded(120,false,&now(),2).unwrap().is_empty());
    assert_eq!(registry.candidates(None).unwrap().len(),2);
}

#[test]
fn bounded_discovery_rejects_excess_stored_bytes_without_cleanup() {
    let redis = support::Redis::start(None);
    let registry = Registry::for_tenant(redis.client(), "byte-limit").unwrap();
    for index in 0..9 {
        let Value::Object(mut card) = current_card(&format!("large-{index}")) else { panic!() };
        card.insert("description".into(), Value::String("x".repeat(950000)));
        registry.register(&Value::Object(card), None, None, &[], &now()).unwrap();
    }
    assert!(matches!(registry.discover_bounded(120, true, &now(), 10), Err(Error::InvalidRecord)));
    assert_eq!(registry.candidates(None).unwrap().len(), 9);
}
