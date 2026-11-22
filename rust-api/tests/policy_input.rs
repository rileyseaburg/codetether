use codetether_api::{
    json::{self, Object, Value},
    policy::input::{RoleConfig, build_input},
};
#[test]
fn matches_python_normalization_for_authenticated_contexts() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/policy_input.json")).unwrap()
    else {
        panic!()
    };
    assert_eq!(cases.len(), 60);
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let Value::Object(user) = &case["user"] else {
            panic!()
        };
        let Value::Object(resource) = &case["resource"] else {
            panic!()
        };
        assert_eq!(
            Value::Object(
                build_input(user, "tasks:read", resource, &RoleConfig::default()).unwrap()
            ),
            case["expected"],
            "case {index}"
        );
    }
}
#[test]
fn malformed_identity_roles_scopes_and_provenance_are_rejected() {
    for user in [
        r#"{}"#,
        r#"{"sub":""}"#,
        r#"{"sub":9}"#,
        r#"{"sub":"user","roles":"admin"}"#,
        r#"{"sub":"user","roles":[1]}"#,
        r#"{"sub":"user","scopes":"tasks:*"}"#,
        r#"{"sub":"user","tenant_id":1}"#,
        r#"{"sub":"user","provenance":"trusted"}"#,
    ] {
        let Value::Object(user) = json::parse(user).unwrap() else {
            panic!()
        };
        assert!(build_input(&user, "tasks:read", &Object::new(), &RoleConfig::default()).is_err());
    }
}
