use codetether_api::{
    json::{self, Object, Value},
    workers::{Profile, ScopeError, scope_task},
};
#[test]
fn valid_profile_scoping_matches_python_without_mutating_task() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/persona_scoping.json")).unwrap()
    else {
        panic!()
    };
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(c) = case else { panic!() };
        let Value::Object(row) = &c["row"] else {
            panic!()
        };
        let original = c["input"].clone();
        let profile = Profile::from_row(row).unwrap();
        let result = scope_task(&c["input"], "trusted-tenant", |tenant, slug| {
            assert_eq!(tenant, "trusted-tenant");
            assert_eq!(slug, "reviewer");
            Ok(Some(profile))
        })
        .unwrap();
        assert_eq!(result.value(), &c["expected"], "case {index}");
        assert_eq!(original, c["input"]);
    }
}
#[test]
fn missing_unavailable_or_malformed_profiles_never_produce_deliverable_tasks() {
    let task = json::parse(r#"{"metadata":{"worker_personality":"reviewer"}}"#).unwrap();
    assert!(matches!(
        scope_task(&task, "tenant", |_, _| Err(ScopeError::Unavailable)),
        Err(ScopeError::Unavailable)
    ));
    assert!(matches!(
        scope_task(&task, "tenant", |_, _| Ok(None)),
        Err(ScopeError::MissingProfile)
    ));
    assert!(matches!(
        scope_task(&task, "", |_, _| panic!("must not lookup without tenant")),
        Err(ScopeError::MissingTenant)
    ));
    for raw in [
        r#"{}"#,
        r#"{"allowed_tools":"invalid","allowed_paths":null,"allowed_namespaces":null}"#,
        r#"{"allowed_tools":[1],"allowed_paths":null,"allowed_namespaces":null}"#,
        r#"{"allowed_tools":"null","allowed_paths":null,"allowed_namespaces":null}"#,
    ] {
        let Value::Object(row) = json::parse(raw).unwrap() else {
            panic!()
        };
        assert!(matches!(
            Profile::from_row(&row),
            Err(ScopeError::InvalidProfile)
        ));
    }
}
#[test]
fn no_persona_does_not_require_lookup_but_bad_metadata_is_rejected() {
    let task = Value::Object(Object::new());
    assert_eq!(
        scope_task(&task, "tenant", |_, _| panic!())
            .unwrap()
            .value(),
        &task
    );
    for raw in [
        r#"{"metadata":true}"#,
        r#"{"metadata":{"worker_personality":17}}"#,
    ] {
        assert!(matches!(
            scope_task(&json::parse(raw).unwrap(), "tenant", |_, _| panic!()),
            Err(ScopeError::InvalidTask)
        ));
    }
}

#[test]
fn tenant_binding_is_required_even_without_persona() {
    let task = Value::Object(Object::new());
    assert!(matches!(
        scope_task(&task, "", |_, _| panic!()),
        Err(ScopeError::MissingTenant)
    ));
    let scoped = scope_task(&task, "trusted-tenant", |_, _| panic!()).unwrap();
    assert_eq!(scoped.tenant(), "trusted-tenant");
}
