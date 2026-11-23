use super::*;
use codetether_api::{
    json::{self, Object, Value},
    policy::{Opa, Rule, access::IdentityVerifier},
    postgres::{
        conversation_runtime::Runtime, execution_claim::Error, mcp_events, rule_events::Event,
        usage,
    },
    protocol::rpc::tasks::AccessError,
};
use std::{cell::Cell, net::TcpListener, sync::Arc};
struct Identity {
    user: Object,
    calls: Cell<usize>,
    fail_at: usize,
}
impl IdentityVerifier for Identity {
    fn verify(&self) -> Result<Object, AccessError> {
        let call = self.calls.get() + 1;
        self.calls.set(call);
        if call >= self.fail_at {
            Err(AccessError::Unauthenticated)
        } else {
            Ok(self.user.clone())
        }
    }
}
fn identity(tenant: &str, role: &str) -> Identity {
    let Value::Object(user)=json::parse(&format!(r#"{{"user_id":"event-user","tenant_id":"{tenant}","roles":["{role}"],"auth_source":"keycloak"}}"#)).unwrap()else{panic!()};
    Identity {
        user,
        calls: Cell::new(0),
        fail_at: usize::MAX,
    }
}
struct Policy(std::process::Child);
impl Drop for Policy {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
        &codetether_api::migrations::bundled(),
    )
    .unwrap();
    let mut conn = db.connect();
    conn.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('event-a','event-a'),('event-b','event-b');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('event-space','Event','/event','event-a'),('event-other','Other','/other','event-b');
        INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action,cooldown_seconds)
        SELECT 'event-'||lpad(i::text,3,'0'),'event-a','Event','event','{"event_type":"build.finished","filter":{"success":false}}','{"codebase_id":"event-space","prompt":"Investigate build"}',0 FROM generate_series(1,101) i;
        INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action,cooldown_seconds) VALUES
        ('event-foreign','event-b','Foreign','event','{"event_type":"build.finished"}','{"codebase_id":"event-space","prompt":"Forbidden"}',0);
    "#).unwrap();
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
    let mut runtime = Runtime {
        signup: None,
        tenant_billing: None,
        billing_portal: None,
        loops: Default::default(),
        mcp: None,
        authentication: (),
        execution_publisher: Arc::new(|_: &codetether_api::execution::AgentTask| Err(())),
        database: config,
        opa,
        roles: Default::default(),
        workers: codetether_api::workers::ConnectedRegistry::new(3, 8).unwrap(),
        routing: Default::default(),
        local_bearer: None,
        local_runtime: None,
    };
    let now = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let data = json::parse(r#"{"success":false,"tenant_id":"event-b"}"#).unwrap();
    let event = |id| Event {
        id,
        workspace: "event-space",
        kind: "build.finished",
        data: &data,
    };
    assert!(matches!(
        runtime.submit_rule_event(&identity("event-a", "viewer"), event("denied"), &now),
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        runtime.submit_rule_event(&identity("event-b", "admin"), event("foreign"), &now),
        Err(Error::Forbidden)
    ));
    let mut revoked = identity("event-a", "admin");
    revoked.fail_at = 5;
    assert!(matches!(
        runtime.submit_rule_event(&revoked, event("revoked"), &now),
        Err(Error::Forbidden)
    ));
    assert_eq!(
        conn.query("SELECT count(*)::text FROM rule_event_inbox", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    let actor = identity("event-a", "admin");
    // Lose the cursor commit after rule effects. Receipts must prevent duplicates.
    conn.batch("CREATE FUNCTION reject_event_cursor() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN IF NEW.position>0 THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END$$; CREATE CONSTRAINT TRIGGER reject_event_cursor AFTER UPDATE ON rule_event_inbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_event_cursor();").unwrap();
    assert!(matches!(
        runtime.submit_rule_event(&actor, event("one"), &now),
        Err(Error::OutcomeUnknown)
    ));
    conn.batch("DROP TRIGGER reject_event_cursor ON rule_event_inbox; DROP FUNCTION reject_event_cursor();").unwrap();
    let mut result = runtime
        .submit_rule_event(&actor, event("one"), &now)
        .unwrap();
    assert_eq!(result["status"], Value::String("pending".into()));
    // Rules added after durable admission must not be added to this event.
    conn.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action) VALUES ('event-new','event-a','New','event','{"event_type":"build.finished"}','{"codebase_id":"event-space","prompt":"New"}')"#).unwrap();
    for _ in 0..5 {
        result = runtime
            .submit_rule_event(&actor, event("one"), &now)
            .unwrap();
        if result["status"] == Value::String("complete".into()) {
            break;
        }
    }
    assert_eq!(result["status"], Value::String("complete".into()));
    assert_eq!(result["total_rules"], Value::from(101_u64));
    assert_eq!(
        conn.query(
            "SELECT count(*)::text FROM tasks WHERE tenant_id='event-a'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("101".into())]]
    );
    assert_eq!(
        runtime
            .submit_rule_event(&actor, event("one"), &now)
            .unwrap(),
        result
    );
    let changed = Value::Null;
    assert!(matches!(
        runtime.submit_rule_event(
            &actor,
            Event {
                data: &changed,
                ..event("one")
            },
            &now
        ),
        Err(Error::Conflict)
    ));
    assert_eq!(
        conn.query(
            "SELECT count(*)::text FROM tasks WHERE tenant_id='event-b'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("0".into())]]
    );
    // Exercise the public MCP adapter with an unmatched, durably complete event.
    let request=codetether_api::mcp::Request::parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"publish_event","arguments":{"event_id":"mcp","codebase_id":"event-space","event_type":"unmatched","data":{}},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#).unwrap();
    let Some(Value::Object(args)) = request.params.get("arguments") else {
        panic!()
    };
    let response = mcp_events::invoke(&runtime, &actor, args, &now).unwrap();
    assert_eq!(response["isError"], Value::Bool(false));
    // Simulate an admitted event whose submitting process exited before draining.
    let Value::String(source) = &result["source"] else {
        panic!()
    };
    conn.query("INSERT INTO rule_event_inbox(source,event_id,tenant_id,owner_id,workspace_id,event_type,event_data,rule_ids) VALUES ($1,'worker','event-a','event-user','event-space','build.finished',$2::jsonb,'[\"event-new\"]'),('other-source','other','event-a','other-user','event-space','build.finished',$2::jsonb,'[\"event-new\"]')",&[Some(source),Some(&json::encode(&data))]).unwrap();
    struct Live {
        user: Object,
        changed: std::sync::atomic::AtomicBool,
    }
    impl IdentityVerifier for Live {
        fn verify(&self) -> Result<Object, AccessError> {
            let mut user = self.user.clone();
            if self.changed.load(std::sync::atomic::Ordering::SeqCst) {
                user.insert("user_id".into(), Value::String("different-user".into()));
            }
            Ok(user)
        }
    }
    let live = Arc::new(Live {
        user: actor.user.clone(),
        changed: std::sync::atomic::AtomicBool::new(false),
    });
    runtime
        .start_event_worker(
            live.clone(),
            "event-space".into(),
            Duration::from_millis(10),
        )
        .unwrap();
    assert!(matches!(
        runtime.start_event_worker(
            live.clone(),
            "event-space".into(),
            Duration::from_millis(10)
        ),
        Err(Error::Conflict)
    ));
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if runtime
            .loops
            .event_status("event-space")
            .unwrap()
            .unwrap()
            .resumed_pages
            > 0
        {
            break;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        conn.query(
            "SELECT position::text FROM rule_event_inbox WHERE event_id='worker'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("1".into())]]
    );
    assert_eq!(
        conn.query(
            "SELECT position::text FROM rule_event_inbox WHERE event_id='other'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("0".into())]]
    );
    assert_eq!(
        conn.query(
            "SELECT count(*)::text FROM tasks WHERE tenant_id='event-a'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("102".into())]]
    );
    live.changed
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if runtime
            .loops
            .event_status("event-space")
            .unwrap()
            .unwrap()
            .halted
            .is_some()
        {
            break;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        runtime
            .loops
            .event_status("event-space")
            .unwrap()
            .unwrap()
            .halted,
        Some(Error::Forbidden)
    );
    runtime.loops.stop_events("event-space").unwrap();
    assert!(runtime.loops.event_status("event-space").unwrap().is_none());
}
