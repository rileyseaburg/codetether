use codetether_api::{
    json::{self, Object, Value},
    rules::cooldown_active,
    timestamp::Timestamp,
    workers::worker_recent,
};
fn time(s: &str) -> Timestamp {
    Timestamp::from_value(&Value::String(s.into())).unwrap()
}
#[test]
fn worker_freshness_and_rule_cooldowns_match_python() {
    let Value::Object(data) = json::parse(include_str!("fixtures/time_gates.json")).unwrap() else {
        panic!()
    };
    let now = time("2026-11-22T12:00:00Z");
    for key in ["freshness", "cooldowns"] {
        let Value::Array(cases) = &data[key] else {
            panic!()
        };
        for (index, c) in cases.iter().enumerate() {
            let Value::Object(c) = c else { panic!() };
            let Value::Number(limit) = &c["limit"] else {
                panic!()
            };
            let limit = limit.as_str().parse().unwrap();
            let result = if key == "freshness" {
                let Value::Object(record) = &c["record"] else {
                    panic!()
                };
                worker_recent(Some(record), limit, &now)
            } else {
                let last = match &c["last"] {
                    Value::String(s) => Some(time(s)),
                    _ => None,
                };
                cooldown_active(last.as_ref(), limit, &now)
            };
            assert_eq!(result, c["expected"] == Value::Bool(true), "{key} {index}");
        }
    }
}
#[test]
fn utc_comparison_preserves_subseconds_and_normalizes_naive_values() {
    assert_eq!(
        time("2026-11-22T12:00:00Z").elapsed_utc_micros(&time("2026-11-22T13:59:59.999999+02:00")),
        1
    );
    assert_eq!(
        time("2026-11-22T12:00:00").elapsed_utc_micros(&time("2026-11-22T07:00:00-05:00")),
        0
    );
    assert!(
        time("2026-11-22T12:00:00")
            .compare_naive(&time("2026-11-22T12:00:00Z"))
            .is_err()
    );
    let invalid = Object::from([
        ("status".into(), Value::String("active".into())),
        ("last_seen".into(), Value::Bool(true)),
    ]);
    assert!(!worker_recent(
        Some(&invalid),
        120,
        &time("2026-11-22T12:00:00Z")
    ));
    assert!(!worker_recent(None, 120, &time("2026-11-22T12:00:00Z")));
}
