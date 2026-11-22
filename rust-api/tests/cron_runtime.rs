use codetether_api::{
    cron::{Runtime, RuntimeError},
    json::{self, Object, Value},
};
use std::cell::Cell;
fn obj(v: &Value) -> &Object {
    let Value::Object(o) = v else { panic!() };
    o
}
fn arr(v: &Value) -> &[Value] {
    let Value::Array(a) = v else { panic!() };
    a
}
fn text(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        Value::Null => None,
        _ => panic!(),
    }
}
fn boolean(v: &Value) -> bool {
    *v == Value::Bool(true)
}
#[test]
fn backend_selection_and_namespace_resolution_match_python() {
    let fixture = json::parse(include_str!("fixtures/cron_runtime.json")).unwrap();
    for (i, c) in arr(&obj(&fixture)["drivers"]).iter().enumerate() {
        let c = obj(c);
        let runtime = Runtime::from_lookup("default", boolean(&c["enabled"]), |key| {
            if key == "CRON_DRIVER" {
                text(&c["configured"]).map(str::to_owned)
            } else {
                None
            }
        });
        let result = runtime.active(boolean(&c["strict"]), boolean(&c["available"]));
        if c.contains_key("invalid") {
            assert!(result.is_err(), "driver {i}");
        } else {
            assert_eq!(
                Some(result.unwrap().as_str()),
                text(&c["expected"]),
                "driver {i}"
            );
        }
    }
    for (i, c) in arr(&obj(&fixture)["namespaces"]).iter().enumerate() {
        let c = obj(c);
        let runtime = Runtime::from_lookup("default", true, |key| match key {
            "CRON_TENANT_NAMESPACE_MODE" => text(&c["mode"]).map(str::to_owned),
            "CRON_ALLOW_CROSS_NAMESPACE" => text(&c["cross"]).map(str::to_owned),
            _ => None,
        });
        let called = Cell::new(false);
        let result = runtime
            .namespace(text(&c["tenant"]), |tenant| {
                called.set(true);
                assert_eq!(Some(tenant), text(&c["tenant"]));
                Ok(text(&c["namespace"]).map(str::to_owned))
            })
            .unwrap();
        assert_eq!(
            Some(result.name.as_str()),
            text(&c["expected"]),
            "namespace {i}"
        );
        assert_eq!(called.get(), !arr(&c["calls"]).is_empty(), "lookup {i}");
    }
}
#[test]
fn namespace_lookup_failure_cannot_become_default_namespace_success() {
    let runtime = Runtime::from_lookup("default", true, |key| {
        (key == "CRON_TENANT_NAMESPACE_MODE").then(|| "true".into())
    });
    assert_eq!(
        runtime.namespace(Some("tenant"), |_| Err(RuntimeError::TenantLookupFailed)),
        Err(RuntimeError::TenantLookupFailed)
    );
    let resolved = runtime
        .namespace(Some("tenant"), |_| Ok(Some("private".into())))
        .unwrap();
    assert_eq!(resolved.name, "default");
    assert!(resolved.ignored_cross_namespace);
}
