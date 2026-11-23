use codetether_api::{
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::{Opa, Rule, access::IdentityVerifier, input::RoleConfig},
    postgres::{loop_http::Services, mcp_builtin, usage},
    protocol::rpc::tasks::AccessError,
};
use std::{
    cell::Cell,
    net::TcpListener,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
struct Policy(std::process::Child);
impl Drop for Policy {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Identity {
    user: Object,
    calls: Cell<usize>,
    revoke: bool,
}
impl IdentityVerifier for Identity {
    fn verify(&self) -> Result<Object, AccessError> {
        let n = self.calls.get();
        self.calls.set(n + 1);
        if self.revoke && n > 0 {
            Err(AccessError::Unauthenticated)
        } else {
            Ok(self.user.clone())
        }
    }
}
fn identity(role: &str, revoke: bool) -> Identity {
    Identity {
        user: Object::from([
            ("user_id".into(), Value::String("user".into())),
            ("tenant_id".into(), Value::String("tenant".into())),
            (
                "roles".into(),
                Value::Array(vec![Value::String(role.into())]),
            ),
            ("auth_source".into(), Value::String("keycloak".into())),
        ]),
        calls: Cell::new(0),
        revoke,
    }
}
#[test]
#[ignore = "requires local OPA binary"]
fn builtin_tools_authorize_and_recheck_without_database_access() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let mut policy = Policy(
        Command::new("opa")
            .args([
                "run",
                "--server",
                "--addr",
                &addr.to_string(),
                "--log-level",
                "error",
            ])
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let opa = Opa::new(addr).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while opa.evaluate(Rule::Access, &Object::new()).is_err() {
        assert!(policy.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let database = usage::Config {
        endpoint: usage::Endpoint::Unix("/nonexistent/database".into()),
        password: None,
        user: "unused".into(),
        database: "unused".into(),
        timeout: Duration::from_secs(1),
    };
    let roles = RoleConfig::default();
    let call = |name: &str, text: &str, who: &Identity| {
        mcp_builtin::invoke(
            name,
            &Object::from([("text".into(), Value::String(text.into()))]),
            who,
            Services {
                database: &database,
                opa: &opa,
                roles: &roles,
            },
        )
    };
    let admin = identity("admin", false);
    let result = call("calculate", "multiply -2 3", &admin).unwrap();
    assert_eq!(result["isError"], Value::Bool(false));
    assert_eq!(
        result["structuredContent"],
        json::parse(r#"{"text":"Calculation: -2.0 multiply 3.0 = -6.0"}"#).unwrap()
    );
    assert_eq!(
        call("analyze_text", "hello world", &admin).unwrap()["isError"],
        Value::Bool(false)
    );
    assert_eq!(
        call("calculate", "add 2 3", &identity("viewer", false)),
        Err(HandlerError::Forbidden)
    );
    assert_eq!(
        call("calculate", "add 2 3", &identity("admin", true)),
        Err(HandlerError::Unauthorized)
    );
    assert_eq!(
        call("calculate", &"x".repeat(16385), &admin),
        Err(HandlerError::InvalidParams)
    );
    assert_eq!(
        call("calculate", &format!("square {}", "9".repeat(200)), &admin).unwrap()["isError"],
        Value::Bool(true)
    );
    let mut key = identity("admin", false);
    key.user
        .insert("auth_source".into(), Value::String("api_key".into()));
    key.user.insert(
        "api_key_scopes".into(),
        Value::Array(vec![Value::String("agent:read".into())]),
    );
    assert_eq!(
        call("calculate", "add 2 3", &key),
        Err(HandlerError::Forbidden)
    );
}

#[test]
fn stateless_agent_responses_match_captured_python_fixtures() {
    let Value::Array(rows) = json::parse(include_str!("fixtures/builtin-agents.json")).unwrap()
    else {
        panic!()
    };
    for row in rows {
        let Value::Object(row) = row else { panic!() };
        let (Value::String(tool), Value::String(text), Value::String(expected)) =
            (&row["tool"], &row["text"], &row["result"])
        else {
            panic!()
        };
        let actual = match tool.as_str() {
            "calculate" => codetether_api::builtin_agents::calculate(text),
            "analyze_text" => codetether_api::builtin_agents::analyze(text),
            _ => panic!(),
        }
        .unwrap();
        assert_eq!(&actual, expected, "{tool}: {text:?}");
    }
}
