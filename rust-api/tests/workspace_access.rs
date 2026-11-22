use codetether_api::{
    conversations::access::{self, Error, Workspace, WorkspaceResolver},
    json::{Object, Value},
    policy::{Opa, access::IdentityVerifier, input::RoleConfig},
    protocol::rpc::tasks::AccessError,
};
struct Identity(Result<Object, AccessError>);
impl IdentityVerifier for Identity {
    fn verify(&self) -> Result<Object, AccessError> {
        self.0.clone()
    }
}
struct NeverResolve;
impl WorkspaceResolver for NeverResolve {
    fn resolve(&self, _: &str) -> Result<Option<Workspace>, Error> {
        panic!("workspace lookup must not happen before identity and policy succeed")
    }
}
#[test]
fn identity_failure_and_policy_outage_do_not_reveal_workspace() {
    let opa = Opa::new("127.0.0.1:1".parse().unwrap()).unwrap();
    for (identity, expected) in [
        (
            Identity(Err(AccessError::Unauthenticated)),
            Error::Unauthenticated,
        ),
        (Identity(Ok(Object::new())), Error::Unauthenticated),
        (
            Identity(Ok(Object::from([
                ("sub".into(), Value::String("user".into())),
                ("tenant_id".into(), Value::String("tenant".into())),
            ]))),
            Error::Unavailable,
        ),
    ] {
        let result = access::authorize_workspace(
            "workspace",
            &identity,
            &NeverResolve,
            &opa,
            &RoleConfig::default(),
        );
        assert!(matches!(result, Err(error) if error == expected));
    }
}
