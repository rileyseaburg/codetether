use super::*;
use codetether_api::{
    agent_memory::{self, Command as Operation},
    json::{self, Object, Value},
    postgres::{agent_memory as storage, execution_claim::Error as StoreError, usage},
};
fn run(config: &usage::Config, tenant: &str, text: &str) -> Result<Option<String>, StoreError> {
    storage::run(config, tenant, &agent_memory::parse(text).unwrap(), |_| {
        Ok(())
    })
}
pub fn exercise() {
    let db = Database::start_transport(true);
    let config = usage::Config {
        endpoint: db.endpoint(),
        password: None,
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    let migrate = || {
        codetether_api::migrations::run(
            codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
            &codetether_api::migrations::bundled(),
        )
        .unwrap()
    };
    assert!(migrate().applied.iter().any(|s| s == "144_agent_memory"));
    assert!(migrate().applied.is_empty());
    let mut conn = db.connect();
    conn.batch("INSERT INTO tenants(id,realm_name) VALUES ('memory-a','memory-a'),('memory-b','memory-b'),('memory-quota','memory-quota')").unwrap();
    let Value::Array(fixtures) =
        json::parse(include_str!("../fixtures/agent-memory.json")).unwrap()
    else {
        panic!()
    };
    for row in fixtures {
        let Value::Object(row) = row else { panic!() };
        let (Value::String(command), Value::String(expected)) = (&row["command"], &row["response"])
        else {
            panic!()
        };
        assert_eq!(
            run(&config, "memory-a", command).unwrap().as_ref(),
            Some(expected),
            "{command}"
        );
    }
    assert_eq!(
        run(&config, "memory-b", "get first").unwrap().as_deref(),
        Some("No data found for key 'first'")
    );
    assert_eq!(run(&config, "absent", "list").unwrap(), None);
    for command in [
        "store overwritten as first",
        "delete first",
        "store forbidden as new-key",
    ] {
        let mut checks = 0;
        assert!(matches!(
            storage::run(
                &config,
                "memory-a",
                &agent_memory::parse(command).unwrap(),
                |owner| {
                    assert_eq!(owner["tenant_id"], Value::String("memory-a".into()));
                    checks += 1;
                    if checks == 2 {
                        Err(StoreError::Forbidden)
                    } else {
                        Ok(())
                    }
                }
            ),
            Err(StoreError::Forbidden)
        ));
    }
    assert_eq!(
        run(&config, "memory-a", "get first").unwrap().as_deref(),
        Some("Retrieved 'first': third")
    );
    assert_eq!(
        run(&config, "memory-a", "get new-key").unwrap().as_deref(),
        Some("No data found for key 'new-key'")
    );
    assert_eq!(
        run(&config, "memory-a", "forget first").unwrap().as_deref(),
        Some("Deleted key 'first'")
    );
    conn.batch("INSERT INTO agent_memory_entries(tenant_id,key,value) SELECT 'memory-quota','key-'||i,'value' FROM generate_series(1,999) i").unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut jobs = vec![];
    for n in 0..2 {
        let config = config.clone();
        let barrier = barrier.clone();
        jobs.push(std::thread::spawn(move || {
            barrier.wait();
            run(
                &config,
                "memory-quota",
                &format!("store value as concurrent-{n}"),
            )
        }));
    }
    let results: Vec<_> = jobs.into_iter().map(|j| j.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(StoreError::Conflict)))
            .count(),
        1
    );
    assert!(run(&config, "memory-quota", "store updated as key-1").is_ok());
    assert!(run(&config, "memory-quota", "delete key-2").is_ok());
    assert!(run(&config, "memory-quota", "store replacement as new-key").is_ok());
    assert_eq!(
        conn.query(
            "SELECT count(*)::text FROM agent_memory_entries WHERE tenant_id='memory-quota'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("1000".into())]]
    );
    assert!(matches!(
        storage::run(
            &config,
            "memory-a",
            &Operation::Get("x".repeat(257)),
            |_| panic!("invalid input")
        ),
        Err(StoreError::Invalid)
    ));
    exercise_mcp(&config);
}
fn exercise_mcp(database: &usage::Config) {
    use codetether_api::{
        mcp::dispatch::HandlerError,
        policy::{Opa, Rule, access::IdentityVerifier, input::RoleConfig},
        postgres::{loop_http::Services, mcp_memory},
        protocol::rpc::tasks::AccessError,
    };
    use std::{cell::Cell, net::TcpListener};
    struct Policy(std::process::Child);
    impl Drop for Policy {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    struct Identity {
        tenant: String,
        role: String,
        calls: Cell<usize>,
        revoke: bool,
    }
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            let calls = self.calls.get() + 1;
            self.calls.set(calls);
            if self.revoke && calls >= 3 {
                return Err(AccessError::Unauthenticated);
            }
            Ok(Object::from([
                ("user_id".into(), Value::String("user".into())),
                ("tenant_id".into(), Value::String(self.tenant.clone())),
                (
                    "roles".into(),
                    Value::Array(vec![Value::String(self.role.clone())]),
                ),
                ("auth_source".into(), Value::String("keycloak".into())),
            ]))
        }
    }
    let id = |tenant: &str, role: &str, revoke| Identity {
        tenant: tenant.into(),
        role: role.into(),
        calls: Cell::new(0),
        revoke,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let mut policy = Policy(
        Command::new("opa")
            .args([
                "run",
                "--server",
                "--addr",
                &address.to_string(),
                "--log-level",
                "error",
            ])
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let opa = Opa::new(address).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while opa.evaluate(Rule::Access, &Object::new()).is_err() {
        assert!(policy.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let roles = RoleConfig::default();
    let invoke = |text: &str, identity: &Identity| {
        mcp_memory::invoke(
            &Object::from([("command".into(), Value::String(text.into()))]),
            identity,
            Services {
                database,
                opa: &opa,
                roles: &roles,
            },
        )
    };
    let admin = id("memory-a", "admin", false);
    assert_eq!(
        invoke("store secret as access", &admin).unwrap()["isError"],
        Value::Bool(false)
    );
    assert_eq!(
        invoke("store changed as access", &id("memory-a", "viewer", false)),
        Err(HandlerError::Forbidden)
    );
    let read = invoke("get access", &id("memory-a", "viewer", false)).unwrap();
    assert_eq!(
        read["structuredContent"],
        json::parse(r#"{"text":"Retrieved 'access': secret"}"#).unwrap()
    );
    let other = invoke("get access", &id("memory-b", "admin", false)).unwrap();
    assert_eq!(
        other["structuredContent"],
        json::parse(r#"{"text":"No data found for key 'access'"}"#).unwrap()
    );
    assert_eq!(
        invoke("store changed as access", &id("memory-a", "admin", true)),
        Err(HandlerError::Forbidden)
    );
    assert_eq!(
        run(database, "memory-a", "get access").unwrap().as_deref(),
        Some("Retrieved 'access': secret")
    );
}
