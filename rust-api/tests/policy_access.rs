use codetether_api::{
    json::{self, Object, Value},
    policy::{
        Opa,
        access::{IdentityVerifier, PolicyAccess, ResourceResolver, ResourceScope, TaskResource},
        input::RoleConfig,
    },
    protocol::rpc::tasks::{AccessError, TaskAccess},
};
struct Identity(Result<Object, AccessError>);
impl IdentityVerifier for Identity {
    fn verify(&self) -> Result<Object, AccessError> {
        self.0.clone()
    }
}
struct NeverResolve;
impl ResourceResolver for NeverResolve {
    fn resolve(&self, _: &str) -> Result<TaskResource, AccessError> {
        panic!("unauthenticated request reached resource lookup")
    }
}
#[test]
fn failed_or_malformed_identity_never_reaches_resource_storage() {
    let opa = Opa::new("127.0.0.1:1".parse().unwrap()).unwrap();
    for context in [Err(AccessError::Unauthenticated), Ok(Object::new())] {
        let identity = Identity(context);
        let access = PolicyAccess {
            opa: &opa,
            identity: &identity,
            resources: &NeverResolve,
            roles: &RoleConfig::default(),
        };
        assert_eq!(
            access.check("tasks:read", "task"),
            Err(AccessError::Unauthenticated)
        );
    }
}
struct Resource(bool);
impl ResourceResolver for Resource {
    fn resolve(&self, _: &str) -> Result<TaskResource, AccessError> {
        Ok(TaskResource {
            id: if self.0 { "wrong" } else { "task" }.into(),
            scope: ResourceScope::Tenant(String::new()),
            owner_id: None,
        })
    }
}
#[test]
fn resource_id_mismatch_and_missing_tenant_are_unavailable() {
    let opa = Opa::new("127.0.0.1:1".parse().unwrap()).unwrap();
    let Value::Object(user) = json::parse(
        r#"{"sub":"user","roles":["viewer"],"auth_source":"keycloak","tenant_id":"one"}"#,
    )
    .unwrap() else {
        panic!()
    };
    let identity = Identity(Ok(user));
    for mismatch in [true, false] {
        let access = PolicyAccess {
            opa: &opa,
            identity: &identity,
            resources: &Resource(mismatch),
            roles: &RoleConfig::default(),
        };
        assert_eq!(
            access.check("tasks:read", "task"),
            Err(AccessError::Unavailable)
        );
    }
}
#[test]
fn production_role_data_retains_custom_inherited_roles() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../policies/data.json");
    let roles = RoleConfig::load(&path, "editor".into(), "viewer".into()).unwrap();
    assert!(roles.known_roles.contains("executive-vp"));
    assert!(roles.known_roles.contains("a2a-user"));
    assert!(RoleConfig::load(&path, "nonexistent-role".into(), "viewer".into()).is_err());
    assert!(RoleConfig::load(&path.join("missing"), "editor".into(), "viewer".into()).is_err());
    let Value::Object(user) = json::parse(r#"{"sub":"user","roles":["executive-vp","offline_access"],"auth_source":"keycloak","tenant_id":"one"}"#).unwrap() else { panic!() };
    let context =
        codetether_api::policy::input::build_input(&user, "tasks:read", &Object::new(), &roles)
            .unwrap();
    let Value::Object(user) = &context["user"] else {
        panic!()
    };
    assert_eq!(user["roles"], json::parse(r#"["executive-vp"]"#).unwrap());
}
