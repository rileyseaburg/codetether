use codetether_api::{
    json::{self, Object, Value},
    policy::{Opa, Rule},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    process::{Child, Command, Stdio},
    time::Duration,
};
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn input(role: &str, action: &str, tenant: &str, source: &str, scopes: &[&str]) -> Object {
    let value = format!(
        r#"{{"user":{{"user_id":"synthetic-user","roles":["{role}"],"tenant_id":"t1","auth_source":"{source}","scopes":{}}},"action":"{action}","resource":{{"tenant_id":"{tenant}","owner_id":"synthetic-user"}},"provenance":{{}}}}"#,
        json::encode(&Value::Array(
            scopes.iter().map(|s| Value::String((*s).into())).collect()
        ))
    );
    let Value::Object(input) = json::parse(&value).unwrap() else {
        panic!()
    };
    input
}
#[test]
fn actual_repository_policies_enforce_roles_tenants_scopes_and_ownership() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let policy_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../policies");
    let mut process = Process(
        Command::new("opa")
            .args([
                "run",
                "--server",
                "--addr",
                &address.to_string(),
                "--log-level",
                "error",
            ])
            .arg(policy_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("opa must be on PATH"),
    );
    let opa = Opa::new(address).unwrap();
    let viewer = input("viewer", "tasks:read", "t1", "keycloak", &[]);
    let mut ready = false;
    for _ in 0..200 {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "isolated OPA exited"
        );
        if opa.evaluate(Rule::Authorization, &viewer).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ready, "isolated OPA failed to become ready");
    exercise_request_access(&opa);
    assert_eq!(opa.evaluate(Rule::Authorization, &viewer), Ok(true));
    assert_eq!(opa.evaluate(Rule::Access, &viewer), Ok(true));
    assert_eq!(
        opa.evaluate(
            Rule::Access,
            &input("viewer", "tasks:read", "t2", "keycloak", &[])
        ),
        Ok(false)
    );
    assert_eq!(
        opa.evaluate(
            Rule::Access,
            &input("viewer", "tasks:read", "t1", "api_key", &[])
        ),
        Ok(false)
    );
    assert_eq!(
        opa.evaluate(
            Rule::Access,
            &input("viewer", "tasks:read", "t1", "api_key", &["tasks:*"])
        ),
        Ok(true)
    );
    assert_eq!(
        opa.evaluate(
            Rule::Authorization,
            &input("viewer", "tasks:write", "t1", "keycloak", &[])
        ),
        Ok(false)
    );
    assert_eq!(
        opa.evaluate(
            Rule::Tenant,
            &input("viewer", "tasks:read", "t2", "keycloak", &[])
        ),
        Ok(false)
    );
    assert_eq!(
        opa.evaluate(
            Rule::Tenant,
            &input("admin", "tasks:read", "t2", "keycloak", &[])
        ),
        Ok(true)
    );
    assert_eq!(
        opa.evaluate(
            Rule::ApiKey,
            &input("viewer", "tasks:read", "t1", "api_key", &[])
        ),
        Ok(false)
    );
    assert_eq!(
        opa.evaluate(
            Rule::ApiKey,
            &input("viewer", "tasks:read", "t1", "api_key", &["tasks:*"])
        ),
        Ok(true)
    );
    assert_eq!(opa.evaluate(Rule::OwnedMutation, &viewer), Ok(true));
    let mut unowned = viewer.clone();
    unowned.insert(
        "resource".into(),
        json::parse(r#"{"tenant_id":"t1","owner_id":"another-user"}"#).unwrap(),
    );
    // This rule has no default false: OPA returns an undefined result for denial.
    // The client reports that explicitly, and never converts it into permission.
    assert!(opa.evaluate(Rule::OwnedMutation, &unowned).is_err());
    drop(process);
    assert!(opa.evaluate(Rule::Authorization, &viewer).is_err());
}
#[test]
fn malformed_and_undefined_decisions_never_grant_access() {
    for body in [
        r#"{}"#,
        r#"{"result":null}"#,
        r#"{"result":"true"}"#,
        r#"{"result":1}"#,
        r#"{"result":true,"result":false}"#,
        "not json",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let opa = Opa::new(listener.local_addr().unwrap()).unwrap();
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket);
            let request = codetether_api::http::read_request(&mut reader).unwrap();
            assert_eq!(request.path(), "/v1/data/authz/allow");
            let input = json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap();
            let Value::Object(input) = input else {
                panic!()
            };
            assert!(input.contains_key("input"));
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        assert!(opa.evaluate(Rule::Authorization, &Object::new()).is_err());
        server.join().unwrap();
    }
}

fn exercise_request_access(opa: &Opa) {
    use codetether_api::{
        policy::{
            access::{
                IdentityVerifier, PolicyAccess, ResourceResolver, ResourceScope, TaskResource,
            },
            input::RoleConfig,
        },
        protocol::rpc::tasks::{AccessError, TaskAccess},
    };
    // Synthetic verifier/resolver for integration testing; no production identity
    // verification is implied by these fixed test inputs.
    struct Identity(Object);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(self.0.clone())
        }
    }
    struct Resource(&'static str);
    impl ResourceResolver for Resource {
        fn resolve(&self, id: &str) -> Result<TaskResource, AccessError> {
            Ok(TaskResource {
                id: id.into(),
                scope: ResourceScope::Tenant(self.0.into()),
                owner_id: Some("synthetic-user".into()),
            })
        }
    }
    let roles = RoleConfig::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../policies/data.json"),
        "editor".into(),
        "editor".into(),
    )
    .unwrap();
    for (role, tenant, source, scopes, permission, expected) in [
        ("viewer", "t1", "keycloak", vec![], "tasks:read", Ok(())),
        (
            "viewer",
            "t1",
            "keycloak",
            vec![],
            "tasks:write",
            Err(AccessError::Forbidden),
        ),
        (
            "viewer",
            "t2",
            "keycloak",
            vec![],
            "tasks:read",
            Err(AccessError::Forbidden),
        ),
        (
            "editor",
            "t1",
            "api_key",
            vec!["tasks:read"],
            "tasks:write",
            Err(AccessError::Forbidden),
        ),
        (
            "executive-vp",
            "t1",
            "keycloak",
            vec![],
            "tasks:write",
            Ok(()),
        ),
    ] {
        let context = input(role, permission, tenant, source, &scopes);
        let Value::Object(user) = &context["user"] else {
            panic!()
        };
        let identity = Identity(user.clone());
        let resolver = Resource(tenant);
        let access = PolicyAccess {
            opa,
            identity: &identity,
            resources: &resolver,
            roles: &roles,
        };
        assert_eq!(access.check(permission, "synthetic-task"), expected);
    }
}
