#[cfg(unix)]
#[path = "support/redis.rs"]
#[allow(dead_code)]
mod redis_support;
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
fn isolated_opa() -> (Process, std::sync::Arc<Opa>) {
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
    let opa = std::sync::Arc::new(Opa::new(address).unwrap());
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
    (process, opa)
}
#[test]
fn actual_repository_policies_enforce_roles_tenants_scopes_and_ownership() {
    let (process, opa) = isolated_opa();
    let viewer = input("viewer", "tasks:read", "t1", "keycloak", &[]);
    #[cfg(unix)]
    exercise_admin_queue_access(&opa);
    exercise_request_access(&opa);
    exercise_native_provenance(&opa);
    exercise_current_a2a_policy(&opa);
    exercise_mcp_dispatch(&opa);
    exercise_mcp_execution_endpoint(&opa);
    exercise_stream_policy(opa.clone());
    exercise_workspace_access(&opa);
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

#[cfg(unix)]
#[test]
fn connected_workers_require_read_scope_and_only_show_live_tenant_streams() {
    use codetether_api::{
        http::Request,
        policy::access::IdentityVerifier,
        postgres::{usage, worker_http},
        protocol::rpc::tasks::AccessError,
        timestamp::Timestamp,
        workers::{ConnectedRegistry, Registration},
    };
    struct Identity(&'static str);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            let Value::Object(user) = input("viewer", "workers:read", "t1", self.0, &[])["user"].clone()
            else {
                panic!()
            };
            Ok(user)
        }
    }
    let (_process, opa) = isolated_opa();
    let database = usage::Config {
        password: None,
        endpoint: usage::Endpoint::Unix("/nonexistent/codetether-test-socket".into()),
        user: "test".into(),
        database: "test".into(),
        timeout: Duration::from_secs(1),
    };
    let workers = ConnectedRegistry::new(2, 8).unwrap();
    // The HTTP runtime supplies naive UTC, which browsers would parse as local time.
    let now = Timestamp::from_value(&Value::String("1970-01-01T00:00:00".into())).unwrap();
    let connect = |tenant: &str| {
        let registration = Registration {
            tenant: tenant.into(),
            id: format!("worker-{tenant}"),
            agent_name: "Builder".into(),
            codebases: vec![],
            capabilities: vec![],
        };
        workers.connect(registration, &now, None).unwrap()
    };
    let local = connect("t1");
    let _foreign = connect("t2");
    let list = |source| worker_http::handle(
        &Request {
            method: "GET".into(), target: "/v1/worker/connected".into(),
            headers: vec![], trailers: vec![], body: vec![],
        },
        &Identity(source),
        worker_http::Services {
            database: &database,
            opa: &opa,
            roles: &Default::default(),
            workers: &workers,
        },
        &now,
    ).expect("connected worker route");
    assert_eq!(list("api_key").status, 403);
    let response = list("keycloak");
    assert_eq!(response.status, 200);
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        body["workers"],
        json::parse(r#"[{"worker_id":"worker-t1","agent_name":"Builder","last_heartbeat":"1970-01-01T00:00:00Z"}]"#).unwrap()
    );
    drop(local);
    assert_eq!(list("keycloak").body, br#"{"workers":[]}"#);
}

fn exercise_workspace_access(opa: &Opa) {
    use codetether_api::{
        conversations::access::{self, Error, Workspace, WorkspaceResolver},
        policy::{access::IdentityVerifier, input::RoleConfig},
        protocol::rpc::tasks::AccessError,
    };
    use std::cell::Cell;
    struct Identity(Object);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(self.0.clone())
        }
    }
    struct Resolver<'a> {
        tenant: Option<&'a str>,
        path: Option<&'a str>,
        missing: bool,
        calls: Cell<usize>,
    }
    impl WorkspaceResolver for Resolver<'_> {
        fn resolve(&self, id: &str) -> Result<Option<Workspace>, Error> {
            self.calls.set(self.calls.get() + 1);
            Ok((!self.missing).then(|| Workspace {
                id: id.into(),
                tenant_id: self.tenant.map(str::to_owned),
                path: self.path.map(str::to_owned),
            }))
        }
    }
    for (role, source, scopes, owner, path, missing, expected) in [
        (
            "editor",
            "keycloak",
            vec![],
            Some("t1"),
            Some(" /workspace "),
            false,
            None,
        ),
        (
            "viewer",
            "keycloak",
            vec![],
            Some("t1"),
            Some("/private"),
            false,
            Some(Error::Forbidden),
        ),
        (
            "admin",
            "keycloak",
            vec![],
            Some("t2"),
            Some("/private"),
            false,
            Some(Error::Forbidden),
        ),
        (
            "admin",
            "keycloak",
            vec![],
            None,
            Some("/private"),
            false,
            Some(Error::Forbidden),
        ),
        (
            "editor",
            "api_key",
            vec!["sessions:read"],
            Some("t1"),
            Some("/private"),
            false,
            Some(Error::Forbidden),
        ),
        (
            "editor",
            "api_key",
            vec!["sessions:write"],
            Some("t1"),
            Some("/workspace"),
            false,
            None,
        ),
        (
            "editor",
            "keycloak",
            vec![],
            Some("t1"),
            Some(" \u{1c}"),
            false,
            Some(Error::Unavailable),
        ),
        (
            "editor",
            "keycloak",
            vec![],
            Some("t1"),
            None,
            false,
            Some(Error::Unavailable),
        ),
        (
            "editor",
            "keycloak",
            vec![],
            Some("t1"),
            None,
            true,
            Some(Error::NotFound),
        ),
    ] {
        let context = input(role, "sessions:write", "t1", source, &scopes);
        let Value::Object(user) = &context["user"] else {
            panic!()
        };
        let identity = Identity(user.clone());
        let resolver = Resolver {
            tenant: owner,
            path,
            missing,
            calls: Cell::new(0),
        };
        let result = access::authorize_workspace(
            "workspace",
            &identity,
            &resolver,
            opa,
            &RoleConfig::default(),
        );
        if let Some(error) = expected {
            assert!(matches!(result,Err(actual) if actual==error));
        } else {
            let binding = result.unwrap();
            assert_eq!(binding.id(), "workspace");
            assert_eq!(Some(binding.path()), path);
            exercise_session_binding(&binding);
        }
        if role == "viewer" || (source == "api_key" && scopes == ["sessions:read"]) {
            assert_eq!(resolver.calls.get(), 0);
        }
    }
    {
        use codetether_api::conversations::{
            access::{SessionResolver, SessionResource},
            memory::{Error as MemoryError, MemoryHistory},
        };
        struct Sessions;
        impl SessionResolver for Sessions {
            fn resolve_session(
                &self,
                tenant: &str,
                workspace: &str,
                session: &str,
            ) -> Result<Option<SessionResource>, Error> {
                Ok(Some(SessionResource {
                    id: session.into(),
                    workspace_id: workspace.into(),
                    tenant_id: Some(tenant.into()),
                }))
            }
        }
        let context = input("editor", "sessions:write", "t1", "keycloak", &[]);
        let Value::Object(user) = &context["user"] else {
            panic!()
        };
        let identity = Identity(user.clone());
        let resolver = Resolver {
            tenant: Some("t1"),
            path: Some("/workspace"),
            missing: false,
            calls: Cell::new(0),
        };
        let bindings: Vec<_> = ["one", "two", "three"]
            .iter()
            .map(|id| {
                access::authorize_workspace(id, &identity, &resolver, opa, &RoleConfig::default())
                    .unwrap()
            })
            .collect();
        let sessions: Vec<_> = bindings
            .iter()
            .map(|b| b.bind_session("shared-id", &Sessions).unwrap())
            .collect();
        let memory = MemoryHistory::new(2, 1024).unwrap();
        let message = |text: &str| {
            Value::Object(Object::from([(
                "content".into(),
                Value::String(text.into()),
            )]))
        };
        memory.append(&sessions[0], message("one")).unwrap();
        memory.append(&sessions[1], message("two")).unwrap();
        let reader = codetether_api::conversations::history_reader::Inputs {
            redis: None,
            memory: Some(&memory),
            agent: None,
            read_local_files: false,
        };
        for (index, expected, excluded) in [(0, "one", "two"), (1, "two", "one")] {
            let loaded = reader
                .read(&sessions[index], 10, |_, _| panic!("scoped memory hit"))
                .unwrap();
            let encoded = json::encode(&loaded.response);
            assert!(encoded.contains(expected));
            assert!(!encoded.contains(excluded));
        }
        assert_eq!(
            memory.snapshot(&sessions[0]).unwrap(),
            Some(vec![message("one")])
        );
        assert_eq!(
            memory.snapshot(&sessions[1]).unwrap(),
            Some(vec![message("two")])
        );
        assert_eq!(
            memory.append(&sessions[2], message("three")),
            Err(MemoryError::Capacity)
        );
        memory.remove(&sessions[0]).unwrap();
        memory.append(&sessions[2], message("three")).unwrap();
        assert_eq!(
            memory.snapshot(&sessions[1]).unwrap(),
            Some(vec![message("two")])
        );
    }
    // Read-only callers can retrieve history, but cannot reuse the binding to
    // mutate the cache or initialize/send to a local agent.
    for source in ["keycloak", "api_key"] {
        use codetether_api::{
            conversations::{
                access::{SessionResolver, SessionResource},
                history,
                history_reader::Inputs,
                local_agent,
            },
            redis::{Client, Endpoint},
        };
        struct Session;
        impl SessionResolver for Session {
            fn resolve_session(
                &self,
                tenant: &str,
                workspace: &str,
                session: &str,
            ) -> Result<Option<SessionResource>, Error> {
                assert_eq!(tenant, "t1");
                Ok(Some(SessionResource {
                    id: session.into(),
                    workspace_id: workspace.into(),
                    tenant_id: Some(tenant.into()),
                }))
            }
        }
        let context = input("viewer", "sessions:read", "t1", source, &["sessions:read"]);
        let Value::Object(user) = &context["user"] else {
            panic!()
        };
        let identity = Identity(user.clone());
        let resolver = Resolver {
            tenant: Some("t1"),
            path: Some("/workspace"),
            missing: false,
            calls: Cell::new(0),
        };
        let workspace = access::authorize_history_workspace(
            "workspace",
            &identity,
            &resolver,
            opa,
            &RoleConfig::default(),
        )
        .unwrap();
        let session = workspace.bind_session("session", &Session).unwrap();
        assert!(!session.may_write());
        let now = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
        assert!(matches!(
            codetether_api::conversations::message_write::prepare(&session, &Object::new(), &now),
            Err(codetether_api::conversations::message_write::Error::Forbidden)
        ));
        let memory = codetether_api::conversations::memory::MemoryHistory::new(1, 1024).unwrap();
        assert_eq!(
            memory.replace(&session, vec![]),
            Err(codetether_api::conversations::memory::Error::Forbidden)
        );
        assert_eq!(
            memory.remove(&session),
            Err(codetether_api::conversations::memory::Error::Forbidden)
        );

        let message = json::parse(r#"{"id":"readable","sessionID":"session"}"#).unwrap();
        let writer_context = input("admin", "sessions:write", "t1", "keycloak", &[]);
        let Value::Object(writer_user) = &writer_context["user"] else {
            panic!()
        };
        let writer = access::authorize_workspace(
            "workspace",
            &Identity(writer_user.clone()),
            &resolver,
            opa,
            &RoleConfig::default(),
        )
        .unwrap();
        let writer_session = writer.bind_session("session", &Session).unwrap();
        memory
            .replace(&writer_session, vec![message.clone()])
            .unwrap();
        let reader = Inputs {
            redis: None,
            memory: Some(&memory),
            agent: None,
            read_local_files: false,
        };
        let loaded = reader
            .read(&session, 1, |_, _| panic!("memory hit"))
            .unwrap();
        assert!(json::encode(&loaded.response).contains("readable"));
        let client = Client::new(Endpoint::Tcp("127.0.0.1:1".parse().unwrap())).unwrap();
        let now = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
        assert_eq!(
            history::append(&client, &session, &message, None, &now),
            Err(history::Error::Forbidden)
        );
        let agent =
            local_agent::LocalAgent::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(10))
                .unwrap();
        assert_eq!(
            agent.resume(&session, None),
            Err(local_agent::Error::Forbidden)
        );
    }
}

fn exercise_session_binding(binding: &codetether_api::conversations::access::WorkspaceBinding) {
    use codetether_api::conversations::access::{Error, SessionResolver, SessionResource};
    struct Lookup {
        id: &'static str,
        workspace: &'static str,
        tenant: Option<&'static str>,
    }
    impl SessionResolver for Lookup {
        fn resolve_session(
            &self,
            tenant: &str,
            workspace: &str,
            session: &str,
        ) -> Result<Option<SessionResource>, Error> {
            assert_eq!((tenant, workspace, session), ("t1", "workspace", "session"));
            Ok(Some(SessionResource {
                id: self.id.into(),
                workspace_id: self.workspace.into(),
                tenant_id: self.tenant.map(str::to_owned),
            }))
        }
    }
    for (id, workspace, tenant, expected) in [
        ("session", "workspace", Some("t1"), None),
        ("session", "workspace", None, None),
        ("session", "foreign", Some("t1"), Some(Error::Forbidden)),
        ("session", "", None, Some(Error::Forbidden)),
        ("session", "workspace", Some("t2"), Some(Error::Forbidden)),
        ("session", "workspace", Some(""), Some(Error::Forbidden)),
        ("wrong", "workspace", Some("t1"), Some(Error::Unavailable)),
    ] {
        let result = binding.bind_session(
            "session",
            &Lookup {
                id,
                workspace,
                tenant,
            },
        );
        if let Some(expected) = expected {
            assert!(matches!(result,Err(error) if error==expected));
        } else {
            let session = result.unwrap();
            assert_eq!(session.id(), "session");
            assert_eq!(session.workspace().path(), binding.path());
        }
    }
    #[cfg(unix)]
    {
        let session = binding
            .bind_session(
                "session",
                &Lookup {
                    id: "session",
                    workspace: "workspace",
                    tenant: Some("t1"),
                },
            )
            .unwrap();
        if session.may_read() {
            exercise_bound_history(&session);
            exercise_memory_history(&session);
        } else {
            exercise_write_only_binding(&session);
        }
    }
    struct Missing(bool);
    impl SessionResolver for Missing {
        fn resolve_session(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Option<SessionResource>, Error> {
            if self.0 {
                Ok(None)
            } else {
                Err(Error::Unavailable)
            }
        }
    }
    assert!(matches!(
        binding.bind_session("session", &Missing(true)),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        binding.bind_session("session", &Missing(false)),
        Err(Error::Unavailable)
    ));
}

#[cfg(unix)]
fn exercise_bound_history(session: &codetether_api::conversations::access::SessionBinding<'_>) {
    use codetether_api::{conversations::history, redis::Reply};
    let redis = redis_support::Redis::start(None);
    let client = redis.client();
    let key = b"a2a:agent:sessions:session:messages";
    assert_eq!(history::cached(&client, session, 10), Ok(None));
    let payload = r#"{"worker_id":"w","updated_at":"now","messages":[{"id":"m1","sessionID":"session","info":{"sessionID":"session"},"parts":[{"sessionID":"session","type":"text","text":"hello"}]},{"id":"m2","info":null,"parts":null}]}"#;
    client
        .command(&[b"SET", key, payload.as_bytes(), b"EX", b"300"])
        .unwrap();
    let result = history::cached(&client, session, 1).unwrap().unwrap();
    let Value::Object(response) = result else {
        panic!()
    };
    assert_eq!(response["source"], Value::String("worker_sync".into()));
    assert_eq!(response["synced_at"], Value::String("now".into()));
    let Value::Array(messages) = &response["messages"] else {
        panic!()
    };
    assert_eq!(messages.len(), 1);
    assert!(matches!(client.command(&[b"TTL",key]).unwrap(),Reply::Integer(n) if n>0));
    assert!(
        client.command(&[b"GET", key]).unwrap() == Reply::Bulk(Some(payload.as_bytes().to_vec()))
    );
    let now = codetether_api::timestamp::Timestamp::from_value(&Value::String(
        "2026-11-22T12:00:00".into(),
    ))
    .unwrap();
    let message =
        json::parse(r#"{"id":"appended","sessionID":"session","role":"user","content":"resume"}"#)
            .unwrap();
    history::append(&client, session, &message, Some("replacement-worker"), &now).unwrap();
    let Reply::Bulk(Some(raw)) = client.command(&[b"GET", key]).unwrap() else {
        panic!()
    };
    let Value::Object(stored) = json::parse(std::str::from_utf8(&raw).unwrap()).unwrap() else {
        panic!()
    };
    assert_eq!(stored["worker_id"], Value::String("w".into()));
    assert!(client.command(&[b"TTL", key]).unwrap() == Reply::Integer(-1));
    let Value::Array(messages) = &stored["messages"] else {
        panic!()
    };
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2], message);
    let foreign = json::parse(r#"{"id":"bad","sessionID":"other"}"#).unwrap();
    assert_eq!(
        history::append(&client, session, &foreign, None, &now),
        Err(history::Error::WrongSession)
    );
    assert!(client.command(&[b"GET", key]).unwrap() == Reply::Bulk(Some(raw)));

    // Simultaneous appends must preserve every acknowledged write exactly once.
    let barrier = std::sync::Barrier::new(8);
    let results = std::thread::scope(|scope| {
        let mut handles = vec![];
        for i in 0..8 {
            let client = client.clone();
            let barrier = &barrier;
            let now = &now;
            handles.push(scope.spawn(move || {
                let message = Value::Object(Object::from([
                    ("id".into(), Value::String(format!("race-{i}"))),
                    ("sessionID".into(), Value::String("session".into())),
                ]));
                barrier.wait();
                (i, history::append(&client, session, &message, None, now))
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let Value::Object(response) = history::cached(&client, session, 100).unwrap().unwrap() else {
        panic!()
    };
    let Value::Array(messages) = &response["messages"] else {
        panic!()
    };
    let successes = results.iter().filter(|(_, result)| result.is_ok()).count();
    assert!(successes > 0);
    assert_eq!(messages.len(), 3 + successes);
    for (i, result) in results {
        let count = messages.iter().filter(|message| matches!(message, Value::Object(fields) if fields.get("id") == Some(&Value::String(format!("race-{i}"))))).count();
        match result {
            Ok(()) => assert_eq!(count, 1),
            Err(history::Error::Conflict) => assert_eq!(count, 0),
            Err(other) => panic!("unexpected append failure: {other:?}"),
        }
    }

    for payload in [
        r#"{"messages":[{"sessionID":"other"}]}"#,
        r#"{"messages":[{"info":{"sessionID":"other"}}]}"#,
        r#"{"messages":[{"parts":[{"session_id":"other"}]}]}"#,
    ] {
        client.command(&[b"SET", key, payload.as_bytes()]).unwrap();
        assert_eq!(
            history::cached(&client, session, 0),
            Err(history::Error::WrongSession)
        );
    }
    for payload in ["broken", r#"{"messages":"not-a-list"}"#] {
        client.command(&[b"SET", key, payload.as_bytes()]).unwrap();
        assert_eq!(
            history::cached(&client, session, 10),
            Err(history::Error::InvalidPayload)
        );
        assert_eq!(
            history::append(&client, session, &message, None, &now),
            Err(history::Error::InvalidPayload)
        );
        assert!(
            client.command(&[b"GET", key]).unwrap()
                == Reply::Bulk(Some(payload.as_bytes().to_vec()))
        );
    }
    let Value::Object(mut row)=json::parse(r#"{"id":"m","session_id":"session","role":"user","content":"hello","model":null,"created_at":"2026-11-22T12:00:00","cost":0,"tokens":{}}"#).unwrap() else{panic!()};
    let expected=json::parse(r#"{"messages":[{"id":"m","sessionID":"session","role":"user","info":{"role":"user","model":null,"content":"hello"},"time":{"created":"2026-11-22T12:00:00"},"model":null,"cost":0,"tokens":{}}],"session_id":"session","source":"database"}"#).unwrap();
    row.insert("tokens".into(), Value::String("{}".into()));
    row.insert("tool_calls".into(), Value::String("[]".into()));
    let record = codetether_api::conversations::records::MessageRecord::from_row(&row).unwrap();
    assert_eq!(
        history::database(session, &[record.fields().clone()]),
        Ok(Some(expected))
    );
    row.insert("session_id".into(), Value::String("other".into()));
    assert_eq!(
        history::database(session, &[row]),
        Err(history::Error::WrongSession)
    );
    assert_eq!(history::database(session, &[]), Ok(None));
    exercise_history_fallback(session, &client);
    use codetether_api::conversations::message_read;
    let response = Value::Object(Object::from([
        ("authorized".into(), Value::Bool(true)),
        ("messages".into(), Value::Array(vec![record.to_value()])),
    ]));
    assert_eq!(
        message_read::decode(session, response).unwrap(),
        vec![record.fields().clone()]
    );
    let mut foreign_record = record.fields().clone();
    foreign_record.insert("session_id".into(), Value::String("foreign".into()));
    let response = Value::Object(Object::from([
        ("authorized".into(), Value::Bool(true)),
        (
            "messages".into(),
            Value::Array(vec![Value::Object(foreign_record)]),
        ),
    ]));
    assert_eq!(
        message_read::decode(session, response),
        Err(message_read::Error::WrongSession)
    );

    let args = message_read::parameters(session, 10).unwrap();
    assert_eq!(
        args,
        vec![
            Value::String("session".into()),
            Value::String("workspace".into()),
            Value::String("t1".into()),
            Value::from(10_i64)
        ]
    );
    assert_eq!(
        message_read::decode(
            session,
            json::parse(r#"{"authorized":false,"messages":[]}"#).unwrap()
        ),
        Err(message_read::Error::Denied)
    );
    assert!(
        message_read::decode(
            session,
            json::parse(r#"{"authorized":true,"messages":[]}"#).unwrap()
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        message_read::decode(session, json::parse(r#"{"messages":[]}"#).unwrap()),
        Err(message_read::Error::InvalidResponse)
    );

    let Value::Object(message) =
        json::parse(r#"{"id":"write","session_id":"session","role":"user","content":"hello"}"#)
            .unwrap()
    else {
        panic!()
    };
    let now = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let write =
        codetether_api::conversations::message_write::prepare(session, &message, &now).unwrap();
    assert_eq!(write.parameters().len(), 11);
    assert_eq!(write.parameters()[6], Value::String("{}".into()));
    assert_eq!(write.parameters()[7], Value::String("[]".into()));
    assert_eq!(write.parameters()[9], Value::String("workspace".into()));
    assert_eq!(write.parameters()[10], Value::String("t1".into()));
    {
        use codetether_api::conversations::session_read;
        assert_eq!(
            session_read::parameters(session.workspace(), 12).unwrap(),
            vec![
                Value::String("workspace".into()),
                Value::String("t1".into()),
                Value::from(12_u64)
            ]
        );
        assert_eq!(
            session_read::decode(
                session.workspace(),
                json::parse(r#"{"authorized":false,"sessions":[]}"#).unwrap()
            ),
            Err(session_read::Error::Denied)
        );
        let payload=json::parse(r#"{"authorized":true,"sessions":[{"id":"s","workspace_id":"workspace","tenant_id":"t1","project_id":null,"directory":null,"title":"Title","version":null,"summary":{},"created_at":null,"updated_at":null}]}"#).unwrap();
        assert_eq!(
            session_read::decode(session.workspace(), payload)
                .unwrap()
                .len(),
            1
        );
        let foreign=json::parse(r#"{"authorized":true,"sessions":[{"id":"s","workspace_id":"foreign","project_id":null,"directory":null,"title":null,"version":null,"summary":{},"created_at":null,"updated_at":null}]}"#).unwrap();
        assert_eq!(
            session_read::decode(session.workspace(), foreign),
            Err(session_read::Error::WrongScope)
        );
    }
    {
        use codetether_api::conversations::session_write;
        let mut row = Object::from([
            ("id".into(), Value::String("new-session".into())),
            ("title".into(), Value::String("title".into())),
        ]);
        let plan = session_write::prepare(session.workspace(), &row, &now).unwrap();
        assert_eq!(plan.parameters()[1], Value::String("workspace".into()));
        assert_eq!(plan.parameters()[9], Value::String("t1".into()));
        assert_eq!(plan.parameters()[6], Value::String("{}".into()));
        row.insert("tenant_id".into(), Value::String("foreign".into()));
        assert!(matches!(
            session_write::prepare(session.workspace(), &row, &now),
            Err(session_write::Error::WrongScope)
        ));
    }
    exercise_worker_sync(session, &client);
    let synced = codetether_api::conversations::worker_message::prepare(
        session, &json::parse(r#"{"id":"synced","sessionID":"session","info":{"role":"assistant","model":{"providerID":"p","modelID":"m"}},"parts":[{"text":"hello"}],"time":{"created":1730000000123}}"#).unwrap(), &now
    ).unwrap();
    assert_eq!(synced.parameters()[2], Value::String("assistant".into()));
    assert_eq!(synced.parameters()[3], Value::String("hello".into()));
    assert_eq!(synced.parameters()[4], Value::String("p/m".into()));
    assert!(matches!(
        codetether_api::conversations::worker_message::prepare(
            session,
            &json::parse(r#"{"id":"foreign","sessionID":"another"}"#).unwrap(),
            &now
        ),
        Err(codetether_api::conversations::worker_message::Error::InvalidMessage)
    ));
}

fn exercise_worker_sync(
    session: &codetether_api::conversations::access::SessionBinding<'_>,
    client: &codetether_api::redis::Client,
) {
    use codetether_api::conversations::worker_sync::{
        self, Assignment, AssignmentResolver, Error, IdentityVerifier, WorkerIdentity,
    };
    struct Identity(&'static str, &'static str);
    impl IdentityVerifier for Identity {
        fn verify_worker(&self) -> Result<WorkerIdentity, Error> {
            Ok(WorkerIdentity {
                id: self.0.into(),
                tenant: self.1.into(),
            })
        }
    }
    struct Resolver {
        worker: &'static str,
        calls: std::cell::Cell<usize>,
    }
    impl AssignmentResolver for Resolver {
        fn resolve(&self, tenant: &str, workspace: &str) -> Result<Option<Assignment>, Error> {
            self.calls.set(self.calls.get() + 1);
            Ok(Some(Assignment {
                workspace: workspace.into(),
                tenant: tenant.into(),
                worker: self.worker.into(),
            }))
        }
    }
    let resolver = Resolver {
        worker: "worker",
        calls: std::cell::Cell::new(0),
    };
    for (id, tenant, claimed, expected) in [
        ("", "t1", "worker", Error::Unauthenticated),
        ("worker", "other", "worker", Error::Forbidden),
        ("worker", "t1", "forged", Error::Forbidden),
    ] {
        assert!(
            matches!(worker_sync::authorize(session, claimed, &Identity(id, tenant), &resolver), Err(e) if e == expected)
        );
    }
    assert_eq!(resolver.calls.get(), 0);
    let permit =
        worker_sync::authorize(session, "worker", &Identity("worker", "t1"), &resolver).unwrap();
    assert_eq!(permit.worker_id(), "worker");
    let workspace_permit = worker_sync::authorize_workspace(
        session.workspace(),
        "worker",
        &Identity("worker", "t1"),
        &resolver,
    )
    .unwrap();
    let Value::Object(worker_session) = json::parse(r#"{"id":"brand-new","title":"title","created_at":0,"created":1730000000123,"updated":1730000001000}"#).unwrap() else { panic!() };
    let clock = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let new_session = workspace_permit
        .prepare_session(&worker_session, &clock)
        .unwrap();
    exercise_session_list_sync(&workspace_permit, session.workspace(), client, &clock);
    assert_eq!(
        new_session.sql(),
        codetether_api::conversations::session_write::WORKER_SQL
    );
    assert_eq!(new_session.parameters()[10], Value::String("worker".into()));
    assert_eq!(
        new_session.parameters()[7],
        Value::String("2024-10-27T03:33:20.123000+00:00".into())
    );
    let mut foreign_session = worker_session.clone();
    foreign_session.insert("workspace_id".into(), Value::String("foreign".into()));
    assert!(
        workspace_permit
            .prepare_session(&foreign_session, &clock)
            .is_err()
    );
    let message = json::parse(r#"{"id":"sync","sessionID":"session","content":"hello"}"#).unwrap();
    let now = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let write = permit.prepare(&message, &now).unwrap();
    assert_eq!(write.parameters().len(), 12);
    assert_eq!(write.parameters()[11], Value::String("worker".into()));
    exercise_worker_batch(&permit, &now);
    exercise_worker_synchronize(&permit, session, client, &now);
    let key = b"a2a:agent:sessions:session:messages";
    use codetether_api::redis::Reply;
    client
        .command(&[b"SET", key, b"old", b"EX", b"60"])
        .unwrap();
    permit
        .publish_snapshot(client, std::slice::from_ref(&message), &now)
        .unwrap();
    assert!(client.command(&[b"TTL", key]).unwrap() == Reply::Integer(-1));
    let Reply::Bulk(Some(saved)) = client.command(&[b"GET", key]).unwrap() else {
        panic!()
    };
    let Value::Object(snapshot) = json::parse(std::str::from_utf8(&saved).unwrap()).unwrap() else {
        panic!()
    };
    assert_eq!(snapshot["worker_id"], Value::String("worker".into()));
    assert_eq!(snapshot["messages"], Value::Array(vec![message.clone()]));
    let foreign = json::parse(r#"{"id":"foreign","sessionID":"another"}"#).unwrap();
    assert!(permit.publish_snapshot(client, &[foreign], &now).is_err());
    assert!(client.command(&[b"GET", key]).unwrap() == Reply::Bulk(Some(saved.clone())));
    let oversized = Value::Object(Object::from([(
        "content".into(),
        Value::String("x".repeat(1024 * 1024)),
    )]));
    assert_eq!(
        permit.publish_snapshot(client, &[oversized], &now),
        Err(codetether_api::conversations::history::Error::Limit)
    );
    assert!(client.command(&[b"GET", key]).unwrap() == Reply::Bulk(Some(saved)));
    permit.publish_snapshot(client, &[], &now).unwrap();
    assert!(
        codetether_api::conversations::history::cached(client, session, 10)
            .unwrap()
            .is_none()
    );
    let reassigned = Resolver {
        worker: "different",
        calls: std::cell::Cell::new(0),
    };
    assert!(matches!(
        worker_sync::authorize(session, "worker", &Identity("worker", "t1"), &reassigned),
        Err(Error::Forbidden)
    ));
}

fn exercise_worker_synchronize(
    permit: &codetether_api::conversations::worker_sync::Permit<'_, '_>,
    session: &codetether_api::conversations::access::SessionBinding<'_>,
    client: &codetether_api::redis::Client,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        conversations::{
            history,
            memory::MemoryHistory,
            message_write::{CommitError, Database},
            worker_sync::{Caches, SyncError},
        },
        redis::{Client, Endpoint, Reply},
    };
    struct Store(bool, usize);
    impl Database for Store {
        fn commit_message(
            &mut self,
            _: &str,
            params: &[Value],
        ) -> Result<Vec<String>, CommitError> {
            self.1 += 1;
            if self.0 {
                return Err(CommitError::OutcomeUnknown);
            }
            let Value::String(id) = &params[0] else {
                panic!()
            };
            Ok(vec![id.clone()])
        }
    }
    let messages =
        vec![json::parse(r#"{"id":"complete","sessionID":"session","content":"new"}"#).unwrap()];
    let memory = MemoryHistory::new(2, 1024).unwrap();
    let mut store = Store(false, 0);
    {
        use codetether_api::{conversations::worker_sync_http, http::Request};
        let mut request = Request {
            method: "POST".into(),
            target: "/v1/agent/workspaces/workspace/sessions/session/messages/sync".into(),
            headers: vec![],
            trailers: vec![],
            body: br#"{"worker_id":"worker","messages":[{"id":"http","content":"hello"}]}"#
                .to_vec(),
        };
        for (target, method, body, status) in [
            (
                "/v1/agent/workspaces/other/sessions/session/messages/sync",
                "POST",
                br#"{"worker_id":"worker","messages":[]}"#.as_slice(),
                403,
            ),
            (
                "/v1/agent/workspaces/workspace/sessions/session/messages/sync",
                "GET",
                br#"{}"#.as_slice(),
                405,
            ),
            (
                "/v1/agent/workspaces/workspace/sessions/session/messages/sync",
                "POST",
                br#"{"worker_id":"imposter","messages":[]}"#.as_slice(),
                403,
            ),
            (
                "/v1/agent/workspaces/workspace/sessions/session/messages/sync",
                "POST",
                br#"{}"#.as_slice(),
                422,
            ),
        ] {
            let bad = Request {
                target: target.into(),
                method: method.into(),
                body: body.to_vec(),
                headers: vec![],
                trailers: vec![],
            };
            let response = worker_sync_http::handle(
                &bad,
                permit,
                &mut store,
                Caches {
                    memory: None,
                    redis: None,
                },
                now,
                |_| panic!("denied request reached billing"),
            );
            assert_eq!(response.status, status);
            assert_eq!(store.1, 0);
        }
        let response = worker_sync_http::handle(
            &request,
            permit,
            &mut store,
            Caches {
                memory: None,
                redis: None,
            },
            now,
            |_| panic!("user message is not billable"),
        );
        assert_eq!(response.status, 200);
        assert_eq!(store.1, 1);
        request.headers.push(codetether_api::http::Header {
            name: "content-type".into(),
            value: b"text/plain".to_vec(),
        });
        let response = worker_sync_http::handle(
            &request,
            permit,
            &mut store,
            Caches {
                memory: None,
                redis: None,
            },
            now,
            |_| panic!(),
        );
        assert_eq!(response.status, 415);
        assert_eq!(store.1, 1);
    }
    let billable = vec![
        json::parse(r#"{"id":"bill1","tenant_id":"forged","role":"assistant","model":"p/m","tokens":{"input":2}}"#).unwrap(),
        json::parse(r#"{"id":"skip","role":"user","model":"p/m","tokens":{"input":2}}"#).unwrap(),
        json::parse(r#"{"id":"bill2","role":"assistant","model":"local","tokens":{"cache":{"read":3}}}"#).unwrap(),
        json::parse(r#"{"id":"invalid","role":"assistant","model":"p/m","tokens":{"input":-1}}"#).unwrap(),
    ];
    let mut recorded = vec![];
    let billed = permit
        .synchronize_with_usage(
            &billable,
            now,
            &mut store,
            Caches {
                memory: None,
                redis: None,
            },
            |request| {
                assert_eq!(request.tenant, "t1");
                assert_eq!(request.session, "session");
                recorded.push(request.message.clone());
                Err(codetether_api::billing::usage::Error::Unavailable)
            },
        )
        .unwrap();
    assert_eq!(billed.sync.committed, 4);
    assert_eq!(recorded, vec!["bill1", "bill2"]);
    assert!(billed.usage[0].as_ref().unwrap().is_err());
    assert!(billed.usage[1].is_none());
    assert!(billed.usage[2].as_ref().unwrap().is_err());
    assert_eq!(
        billed.usage[3],
        Some(Err(codetether_api::billing::usage::Error::InvalidRequest))
    );
    let mut denied = Store(true, 0);
    assert!(
        permit
            .synchronize_with_usage(
                &billable,
                now,
                &mut denied,
                Caches {
                    memory: None,
                    redis: None
                },
                |_| panic!("failed persistence reached billing")
            )
            .is_err()
    );
    let result = permit
        .synchronize(
            &messages,
            now,
            &mut store,
            Caches {
                memory: Some(&memory),
                redis: Some(client),
            },
        )
        .unwrap();
    assert_eq!(result.committed, 1);
    assert_eq!(result.caches.memory, Some(Ok(())));
    assert_eq!(result.caches.redis, Some(Ok(())));
    assert_eq!(memory.snapshot(session).unwrap(), Some(messages.clone()));
    let key = b"a2a:agent:sessions:session:messages";
    let saved = client.command(&[b"GET", key]).unwrap();
    let mut failed = Store(true, 0);
    assert!(matches!(
        permit.synchronize(
            &messages,
            now,
            &mut failed,
            Caches {
                memory: Some(&memory),
                redis: Some(client)
            }
        ),
        Err(SyncError::Persistence(_))
    ));
    assert_eq!(failed.1, 1);
    assert!(client.command(&[b"GET", key]).unwrap() == saved);
    let tiny = MemoryHistory::new(1, 2).unwrap();
    let result = permit
        .synchronize(
            &messages,
            now,
            &mut store,
            Caches {
                memory: Some(&tiny),
                redis: Some(client),
            },
        )
        .unwrap();
    assert!(matches!(result.caches.memory, Some(Err(_))));
    assert_eq!(result.caches.redis, Some(Ok(())));
    let unavailable = Client::new(Endpoint::Tcp("127.0.0.1:1".parse().unwrap())).unwrap();
    let result = permit
        .synchronize(
            &messages,
            now,
            &mut store,
            Caches {
                memory: Some(&memory),
                redis: Some(&unavailable),
            },
        )
        .unwrap();
    assert_eq!(result.caches.memory, Some(Ok(())));
    assert!(matches!(result.caches.redis, Some(Err(_))));
    let result = permit
        .synchronize(
            &[],
            now,
            &mut store,
            Caches {
                memory: Some(&memory),
                redis: Some(client),
            },
        )
        .unwrap();
    assert_eq!(result.committed, 0);
    assert_eq!(memory.snapshot(session).unwrap(), Some(vec![]));
    assert!(history::cached(client, session, 10).unwrap().is_none());
    assert!(matches!(
        client.command(&[b"GET", key]).unwrap(),
        Reply::Bulk(Some(_))
    ));
}

fn exercise_worker_batch(
    permit: &codetether_api::conversations::worker_sync::Permit<'_, '_>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::conversations::{
        message_write::{CommitError, Database, WORKER_UPSERT_SQL},
        worker_sync::Error,
    };
    struct Store {
        calls: usize,
        fail: Option<(usize, CommitError)>,
    }
    impl Database for Store {
        fn commit_message(
            &mut self,
            sql: &str,
            parameters: &[Value],
        ) -> Result<Vec<String>, CommitError> {
            assert_eq!(sql, WORKER_UPSERT_SQL);
            assert_eq!(parameters[11], Value::String("worker".into()));
            let index = self.calls;
            self.calls += 1;
            if let Some((at, error)) = self.fail
                && index == at
            {
                return Err(error);
            }
            let Value::String(id) = &parameters[0] else {
                panic!()
            };
            Ok(vec![id.clone()])
        }
    }
    let messages: Vec<_> = (0..3)
        .map(|i| {
            json::parse(&format!(
                r#"{{"id":"message{i}","sessionID":"session","content":"hello"}}"#
            ))
            .unwrap()
        })
        .collect();
    for error in [
        CommitError::Unavailable,
        CommitError::OutcomeUnknown,
        CommitError::Denied,
        CommitError::InvalidResult,
    ] {
        for at in 0..3 {
            let mut store = Store {
                calls: 0,
                fail: Some((at, error)),
            };
            let result = permit
                .prepare_batch(&messages, now)
                .unwrap()
                .commit(&mut store, |_| -> Result<(), ()> {
                    panic!("partial batch published")
                });
            assert!(
                matches!(result, Err(failure) if failure.committed == at && failure.error == error)
            );
            assert_eq!(store.calls, at + 1);
        }
    }
    for publication in [Ok(()), Err("cache failed")] {
        let mut store = Store {
            calls: 0,
            fail: None,
        };
        let published = std::cell::Cell::new(0);
        let result = permit
            .prepare_batch(&messages, now)
            .unwrap()
            .commit(&mut store, |snapshot| {
                assert_eq!(snapshot, messages);
                published.set(published.get() + 1);
                publication
            })
            .unwrap();
        assert_eq!(result.committed, 3);
        assert_eq!(result.publication, publication);
        assert_eq!(published.get(), 1);
        assert_eq!(store.calls, 3);
    }
    let mut invalid = messages.clone();
    invalid.push(json::parse(r#"{"id":"foreign","sessionID":"other"}"#).unwrap());
    assert!(matches!(
        permit.prepare_batch(&invalid, now),
        Err(Error::InvalidMessage(_))
    ));
    assert!(matches!(
        permit.prepare_batch(&vec![messages[0].clone(); 4097], now),
        Err(Error::BatchLimit)
    ));
    let mut store = Store {
        calls: 0,
        fail: None,
    };
    let empty = permit
        .prepare_batch(&[], now)
        .unwrap()
        .commit(&mut store, |snapshot| {
            assert!(snapshot.is_empty());
            Ok::<(), ()>(())
        })
        .unwrap();
    assert_eq!(empty.committed, 0);
    assert_eq!(store.calls, 0);
}

#[cfg(unix)]
fn exercise_history_fallback(
    session: &codetether_api::conversations::access::SessionBinding<'_>,
    client: &codetether_api::redis::Client,
) {
    use codetether_api::conversations::history_reader::{DatabaseUnavailable, Inputs, Source};
    {
        use codetether_api::conversations::{session_details as detail, session_read};
        let row = json::parse(r#"{"authorized":true,"sessions":[{"id":"session","workspace_id":"workspace","tenant_id":"t1","summary":{},"project_id":null,"directory":null,"title":"persisted","version":null,"created_at":null,"updated_at":null}]}"#).unwrap();
        let sources = detail::Inputs {
            agent: None,
            read_local_files: false,
        };
        let result = sources
            .read(session, |binding| {
                assert_eq!(
                    detail::parameters(binding).unwrap(),
                    vec![
                        Value::String("workspace".into()),
                        Value::String("t1".into()),
                        Value::String("session".into())
                    ]
                );
                Ok(row.clone())
            })
            .unwrap()
            .unwrap();
        assert_eq!(result.source, detail::Source::Database);
        assert!(result.degraded.is_empty());
        assert!(
            sources
                .read(session, |_| Ok(json::parse(
                    r#"{"authorized":true,"sessions":[]}"#
                )
                .unwrap()))
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            sources.read(session, |_| Err(detail::DatabaseUnavailable)),
            Err(detail::Error::Unavailable)
        ));
        assert!(matches!(
            detail::decode(
                session,
                json::parse(r#"{"authorized":false,"sessions":[]}"#).unwrap()
            ),
            Err(detail::Error::Database(session_read::Error::Denied))
        ));
        {
            use codetether_api::{conversations::session_details_http as http, http::Request};
            let mut request = Request {
                method: "GET".into(),
                target: "/v1/agent/workspaces/workspace/sessions/session".into(),
                headers: vec![],
                trailers: vec![],
                body: vec![],
            };
            let sources = || detail::Inputs {
                agent: None,
                read_local_files: false,
            };
            let response = http::handle(&request, session, sources(), |_| Ok(row.clone()));
            assert_eq!(response.status, 200);
            assert_eq!(
                json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),
                result.response
            );
            assert!(
                response
                    .headers
                    .contains(&("Cache-Control".into(), "no-store".into()))
            );
            assert_eq!(
                http::handle(&request, session, sources(), |_| Ok(json::parse(
                    r#"{"authorized":true,"sessions":[]}"#
                )
                .unwrap()))
                .status,
                404
            );
            assert_eq!(
                http::handle(&request, session, sources(), |_| Ok(json::parse(
                    r#"{"authorized":false,"sessions":[]}"#
                )
                .unwrap()))
                .status,
                403
            );
            assert_eq!(
                http::handle(&request, session, sources(), |_| Err(
                    detail::DatabaseUnavailable
                ))
                .status,
                503
            );
            assert_eq!(
                http::handle(&request, session, sources(), |_| Ok(Value::Null)).status,
                503
            );
            for (method, path, status) in [
                (
                    "POST",
                    "/v1/agent/workspaces/workspace/sessions/session",
                    405,
                ),
                ("GET", "/v1/agent/workspaces/foreign/sessions/session", 403),
                (
                    "GET",
                    "/v1/agent/workspaces/workspace/sessions/foreign",
                    403,
                ),
                (
                    "GET",
                    "/v1/agent/workspaces/workspace/sessions/session/messages",
                    404,
                ),
            ] {
                request.method = method.into();
                request.target = path.into();
                assert_eq!(
                    http::handle(&request, session, sources(), |_| panic!(
                        "rejected request reached storage"
                    ))
                    .status,
                    status
                );
            }
        }
        let Value::Object(mut envelope) = row else {
            panic!()
        };
        let Value::Array(mut rows) = envelope.remove("sessions").unwrap() else {
            panic!()
        };
        let Value::Object(row) = &mut rows[0] else {
            panic!()
        };
        row.insert("id".into(), Value::String("other".into()));
        envelope.insert("sessions".into(), Value::Array(rows));
        assert!(matches!(
            detail::decode(session, Value::Object(envelope)),
            Err(detail::Error::Database(session_read::Error::WrongScope))
        ));
    }
    exercise_local_resume(session);
    exercise_resume_task(session);
    exercise_remote_resume(session);
    exercise_resume_target(session);
    let key = b"a2a:agent:sessions:session:messages";
    let memory = codetether_api::conversations::memory::MemoryHistory::new(2, 4096).unwrap();
    memory
        .replace(
            session,
            vec![json::parse(r#"{"id":"memory","sessionID":"session"}"#).unwrap()],
        )
        .unwrap();
    let inputs = Inputs {
        redis: Some(client),
        memory: Some(&memory),
        agent: None,
        read_local_files: false,
    };
    {
        use codetether_api::{conversations::history_http, http::Request};
        let mut request = Request {
            method: "GET".into(),
            target: "/v1/agent/workspaces/workspace/sessions/session/messages?limit=1".into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        };
        let sources = || Inputs {
            redis: None,
            memory: Some(&memory),
            agent: None,
            read_local_files: false,
        };
        let response =
            history_http::handle(&request, session, sources(), |_, _| panic!("memory hit"));
        assert_eq!(response.status, 200);
        assert_eq!(json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(), json::parse(r#"{"messages":[{"id":"memory","sessionID":"session"}],"session_id":"session","source":"worker_sync"}"#).unwrap());
        assert!(
            response
                .headers
                .contains(&("Cache-Control".into(), "no-store".into()))
        );
        for (method, path, status) in [
            (
                "GET",
                "/v1/agent/workspaces/foreign/sessions/session/messages",
                403,
            ),
            (
                "GET",
                "/v1/agent/workspaces/workspace/sessions/foreign/messages",
                403,
            ),
            (
                "POST",
                "/v1/agent/workspaces/workspace/sessions/session/messages",
                405,
            ),
            (
                "GET",
                "/v1/agent/workspaces/workspace/sessions/session/messages?limit=-1",
                422,
            ),
            (
                "GET",
                "/v1/agent/workspaces/workspace/sessions/session/unknown",
                404,
            ),
        ] {
            request.method = method.into();
            request.target = path.into();
            assert_eq!(
                history_http::handle(&request, session, sources(), |_, _| panic!(
                    "rejected request reached storage"
                ))
                .status,
                status
            );
        }
        request.method = "GET".into();
        request.target = "/v1/agent/workspaces/workspace/sessions/session/messages".into();
        let none = || Inputs {
            redis: None,
            memory: None,
            agent: None,
            read_local_files: false,
        };
        let unavailable =
            history_http::handle(&request, session, none(), |_, _| Err(DatabaseUnavailable));
        assert_eq!(unavailable.status, 503);
        assert!(
            !std::str::from_utf8(&unavailable.body)
                .unwrap()
                .contains("messages")
        );
        let empty = history_http::handle(&request, session, none(), |binding, limit| {
            assert_eq!(binding.id(), "session");
            assert_eq!(limit, 100);
            Ok(vec![])
        });
        assert_eq!(empty.status, 200);
    }
    client
        .command(&[
            b"SET",
            key,
            br#"{"messages":[{"id":"redis","sessionID":"session"}]}"#,
        ])
        .unwrap();
    let loaded = inputs
        .read(session, 1, |_, _| {
            panic!("cache hit must not query database")
        })
        .unwrap();
    assert!(loaded.degraded.is_empty());
    assert!(json::encode(&loaded.response).contains("redis"));
    client.command(&[b"SET", key, b"invalid"]).unwrap();
    let loaded = inputs
        .read(session, 1, |_, _| {
            panic!("memory hit must not query database")
        })
        .unwrap();
    assert_eq!(loaded.degraded, [Source::Redis]);
    assert!(json::encode(&loaded.response).contains("memory"));
    client.command(&[b"DEL", key]).unwrap();
    let foreign = vec![json::parse(r#"{"sessionID":"foreign"}"#).unwrap()];
    assert_eq!(
        memory.replace(session, foreign),
        Err(codetether_api::conversations::memory::Error::InvalidHistory)
    );
    // Rejected data cannot enter the cache. Removing the valid entry produces
    // an ordinary miss, which falls back to durable history.
    memory.remove(session).unwrap();
    let loaded = inputs
        .read(session, 12, |binding, limit| {
            assert_eq!(binding.id(), "session");
            assert_eq!(limit, 12);
            let Value::Object(row) =
                json::parse(r#"{"id":"database","session_id":"session","content":"safe"}"#)
                    .unwrap()
            else {
                panic!()
            };
            Ok(vec![row])
        })
        .unwrap();
    assert!(loaded.degraded.is_empty());
    assert!(json::encode(&loaded.response).contains("database"));
    assert!(!json::encode(&loaded.response).contains("foreign"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let agent = codetether_api::conversations::local_agent::LocalAgent::new(
        listener.local_addr().unwrap(),
        Duration::from_secs(2),
    )
    .unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let request =
            codetether_api::http::read_request(&mut BufReader::new(socket.try_clone().unwrap()))
                .unwrap();
        assert_eq!(request.method, "GET");
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]")
            .unwrap();
    });
    let live = Inputs {
        redis: None,
        memory: None,
        agent: Some(&agent),
        read_local_files: false,
    };
    let empty = live
        .read(session, 1, |_, _| {
            panic!("successful empty agent history must stop fallback")
        })
        .unwrap();
    assert_eq!(
        empty.response,
        json::parse(r#"{"messages":[],"session_id":"session"}"#).unwrap()
    );
    server.join().unwrap();
    let failure = inputs.read(session, 1, |_, _| Err(DatabaseUnavailable));
    assert!(matches!(failure,Err(sources) if sources==[Source::Database]));
    let loaded = inputs.read(session, 1, |_, _| Ok(vec![])).unwrap();
    assert_eq!(
        loaded.response,
        json::parse(r#"{"messages":[],"session_id":"session","source":"local_state"}"#).unwrap()
    );
}

fn exercise_memory_history(session: &codetether_api::conversations::access::SessionBinding<'_>) {
    use codetether_api::conversations::memory::{Error, MemoryHistory};
    let memory = MemoryHistory::new(2, 4096).unwrap();
    assert!(memory.snapshot(session).unwrap().is_none());
    let message = |id: &str| {
        Value::Object(Object::from([
            ("id".into(), Value::String(id.into())),
            ("sessionID".into(), Value::String(session.id().into())),
        ]))
    };
    memory.append(session, message("initial")).unwrap();
    std::thread::scope(|scope| {
        for i in 0..8 {
            let memory = &memory;
            let message = message(&format!("thread-{i}"));
            scope.spawn(move || memory.append(session, message).unwrap());
        }
    });
    let snapshot = memory.snapshot(session).unwrap().unwrap();
    assert_eq!(snapshot.len(), 9);
    let foreign = json::parse(r#"{"sessionID":"foreign"}"#).unwrap();
    assert_eq!(
        memory.replace(session, vec![foreign]),
        Err(Error::InvalidHistory)
    );
    assert_eq!(memory.snapshot(session).unwrap().unwrap(), snapshot);
    let huge = Value::Object(Object::from([(
        "content".into(),
        Value::String("x".repeat(5000)),
    )]));
    assert_eq!(memory.append(session, huge), Err(Error::Capacity));
    assert_eq!(memory.snapshot(session).unwrap().unwrap(), snapshot);
    memory.replace(session, vec![message("replaced")]).unwrap();
    assert_eq!(memory.snapshot(session).unwrap().unwrap().len(), 1);
    memory.remove(session).unwrap();
    assert!(memory.snapshot(session).unwrap().is_none());
}

#[cfg(unix)]
fn exercise_write_only_binding(
    session: &codetether_api::conversations::access::SessionBinding<'_>,
) {
    use codetether_api::{
        conversations::{
            history,
            history_reader::{Inputs, Source},
            local_agent, local_files, memory, message_read,
        },
        redis::{Client, Endpoint},
    };
    assert!(session.may_write());
    assert!(!session.may_read());
    assert!(matches!(
        codetether_api::conversations::session_read::parameters(session.workspace(), 10),
        Err(codetether_api::conversations::session_read::Error::Forbidden)
    ));
    assert!(matches!(
        codetether_api::conversations::session_details::parameters(session),
        Err(codetether_api::conversations::session_details::Error::Forbidden)
    ));
    let client = Client::new(Endpoint::Tcp("127.0.0.1:1".parse().unwrap())).unwrap();
    assert_eq!(
        history::cached(&client, session, 10),
        Err(history::Error::Forbidden)
    );
    assert_eq!(
        history::database(session, &[]),
        Err(history::Error::Forbidden)
    );
    assert_eq!(
        message_read::parameters(session, 10),
        Err(message_read::Error::Forbidden)
    );
    assert_eq!(
        message_read::decode(session, Value::Null),
        Err(message_read::Error::Forbidden)
    );
    assert_eq!(
        local_files::history(session),
        Err(local_files::Error::Forbidden)
    );
    assert_eq!(
        local_files::details(session),
        Err(local_files::Error::Forbidden)
    );
    let agent =
        local_agent::LocalAgent::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(10))
            .unwrap();
    assert_eq!(
        agent.history(session, 10),
        Err(local_agent::Error::Forbidden)
    );
    assert_eq!(agent.details(session), Err(local_agent::Error::Forbidden));
    let memory = memory::MemoryHistory::new(1, 1024).unwrap();
    let message =
        json::parse(r#"{"id":"write-only","sessionID":"session","content":"new"}"#).unwrap();
    memory.append(session, message).unwrap();
    assert_eq!(memory.snapshot(session), Err(memory::Error::Forbidden));
    let sources = Inputs {
        redis: Some(&client),
        memory: None,
        agent: Some(&agent),
        read_local_files: true,
    };
    assert!(
        matches!(sources.read(session,10,|_,_|panic!("denied read reached database")),Err(errors) if errors==[Source::Authorization])
    );
}

fn exercise_session_list_sync(
    permit: &codetether_api::conversations::worker_sync::WorkspacePermit<'_>,
    workspace: &codetether_api::conversations::access::WorkspaceBinding,
    client: &codetether_api::redis::Client,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        conversations::{message_write::CommitError, session_sync, session_write},
        redis::Reply,
    };
    struct Store {
        calls: usize,
        fail: Option<usize>,
    }
    impl session_write::Database for Store {
        fn commit_session(
            &mut self,
            sql: &str,
            parameters: &[Value],
        ) -> Result<Vec<String>, CommitError> {
            assert_eq!(sql, session_write::WORKER_SQL);
            assert_eq!(parameters[10], Value::String("worker".into()));
            let index = self.calls;
            self.calls += 1;
            if self.fail == Some(index) {
                return Err(CommitError::OutcomeUnknown);
            }
            let Value::String(id) = &parameters[0] else {
                panic!()
            };
            Ok(vec![id.clone()])
        }
    }
    use codetether_api::conversations::session_memory::{Error as MemoryError, MemorySessions};
    let memory = MemorySessions::new(2, 4096).unwrap();
    assert!(memory.snapshot(workspace).unwrap().is_none());
    let sessions = vec![
        Object::from([("id".into(), Value::String("first".into()))]),
        Object::from([("id".into(), Value::String("second".into()))]),
    ];
    {
        use codetether_api::{
            conversations::session_sync_http,
            http::{Header, Request},
        };
        let mut request = Request {
            method: "POST".into(),
            target: "/v1/agent/workspaces/workspace/sessions/sync".into(),
            headers: vec![Header {
                name: "Content-Type".into(),
                value: b"application/json".to_vec(),
            }],
            trailers: vec![],
            body: br#"{"worker_id":"worker","sessions":[{"id":"first"},{"id":"second"}]}"#.to_vec(),
        };
        let mut store = Store {
            calls: 0,
            fail: None,
        };
        let response = session_sync_http::handle(
            &request,
            permit,
            &mut store,
            session_sync::Caches {
                redis: Some(client),
                memory: Some(&memory),
            },
            now,
        );
        assert_eq!(response.status, 200);
        assert_eq!(
            json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),
            json::parse(r#"{"success":true,"sessions_count":2}"#).unwrap()
        );
        assert_eq!(store.calls, 2);
        assert_eq!(memory.snapshot(workspace).unwrap(), Some(sessions.clone()));
        let snapshot_key = b"a2a:agent:workspaces:workspace:sessions";
        client
            .command(&[b"SET", snapshot_key, b"unchanged"])
            .unwrap();
        let mut failed = Store {
            calls: 0,
            fail: Some(1),
        };
        let response = session_sync_http::handle(
            &request,
            permit,
            &mut failed,
            session_sync::Caches {
                redis: Some(client),
                memory: Some(&memory),
            },
            now,
        );
        assert_eq!(response.status, 503);
        assert_eq!(failed.calls, 2);
        assert_eq!(memory.snapshot(workspace).unwrap(), Some(sessions.clone()));
        let Value::Object(error) =
            json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(error["committed_sessions"], Value::from(1_u64));
        assert_eq!(error["outcome_unknown"], Value::Bool(true));
        assert!(
            client.command(&[b"GET", snapshot_key]).unwrap()
                == Reply::Bulk(Some(b"unchanged".to_vec()))
        );
        let good_body = request.body.clone();
        for (method, workspace_id, body, media, expected) in [
            (
                "POST",
                "foreign",
                good_body.as_slice(),
                "application/json",
                403,
            ),
            (
                "GET",
                "workspace",
                good_body.as_slice(),
                "application/json",
                405,
            ),
            ("POST", "workspace", good_body.as_slice(), "text/plain", 415),
            (
                "POST",
                "workspace",
                br#"{"worker_id":"foreign","sessions":[]}"#.as_slice(),
                "application/json",
                403,
            ),
            (
                "POST",
                "workspace",
                br#"{"worker_id":"worker","sessions":[{"id":"s","tenant_id":"foreign"}]}"#
                    .as_slice(),
                "application/json",
                403,
            ),
            (
                "POST",
                "workspace",
                br#"{"worker_id":"worker","sessions":[{"id":"first"},{}]}"#.as_slice(),
                "application/json",
                422,
            ),
        ] {
            request.method = method.into();
            request.target = format!("/v1/agent/workspaces/{workspace_id}/sessions/sync");
            request.body = body.to_vec();
            request.headers[0].value = media.as_bytes().to_vec();
            let mut untouched = Store {
                calls: 0,
                fail: None,
            };
            assert_eq!(
                session_sync_http::handle(
                    &request,
                    permit,
                    &mut untouched,
                    session_sync::Caches {
                        redis: Some(client),
                        memory: Some(&memory)
                    },
                    now
                )
                .status,
                expected
            );
            assert_eq!(untouched.calls, 0);
        }
    }
    let key = b"a2a:agent:workspaces:workspace:sessions";
    client
        .command(&[b"SET", key, b"old", b"EX", b"60"])
        .unwrap();
    let mut failed = Store {
        calls: 0,
        fail: Some(1),
    };
    assert!(matches!(
        session_sync::run(
            permit,
            &sessions,
            now,
            &mut failed,
            session_sync::Caches {
                redis: Some(client),
                memory: Some(&memory)
            }
        ),
        Err(session_sync::Error::Persistence {
            committed: 1,
            error: CommitError::OutcomeUnknown
        })
    ));
    assert_eq!(failed.calls, 2);
    assert!(client.command(&[b"GET", key]).unwrap() == Reply::Bulk(Some(b"old".to_vec())));
    let mut store = Store {
        calls: 0,
        fail: None,
    };
    let mut invalid = sessions.clone();
    invalid.push(Object::new());
    assert!(matches!(
        session_sync::run(
            permit,
            &invalid,
            now,
            &mut store,
            session_sync::Caches {
                redis: Some(client),
                memory: Some(&memory)
            }
        ),
        Err(session_sync::Error::InvalidSession(_))
    ));
    assert_eq!(store.calls, 0);
    let result = session_sync::run(
        permit,
        &sessions,
        now,
        &mut store,
        session_sync::Caches {
            redis: Some(client),
            memory: Some(&memory),
        },
    )
    .unwrap();
    assert_eq!(result.committed, 2);
    assert_eq!(result.cache, Some(Ok(())));
    assert!(client.command(&[b"TTL", key]).unwrap() == Reply::Integer(-1));
    let Reply::Bulk(Some(raw)) = client.command(&[b"GET", key]).unwrap() else {
        panic!()
    };
    let Value::Object(payload) = json::parse(std::str::from_utf8(&raw).unwrap()).unwrap() else {
        panic!()
    };
    assert_eq!(
        payload["sessions"],
        Value::Array(sessions.into_iter().map(Value::Object).collect())
    );
    assert_eq!(payload["worker_id"], Value::String("worker".into()));
    let loaded = codetether_api::conversations::session_cache::read(client, workspace)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.sessions.len(), 2);
    assert_eq!(loaded.synced_at, Value::String(now.isoformat()));
    client.command(&[b"EXPIRE", key, b"60"]).unwrap();
    assert!(
        codetether_api::conversations::session_cache::read(client, workspace)
            .unwrap()
            .is_some()
    );
    assert!(matches!(client.command(&[b"TTL",key]).unwrap(),Reply::Integer(n) if n>0));
    client
        .command(&[
            b"SET",
            key,
            br#"{"sessions":[{"id":"foreign","tenant_id":"other"}]}"#,
        ])
        .unwrap();
    assert!(matches!(
        codetether_api::conversations::session_cache::read(client, workspace),
        Err(codetether_api::conversations::session_cache::Error::WrongScope)
    ));
    client.command(&[b"SET", key, b"invalid json"]).unwrap();
    assert!(matches!(
        codetether_api::conversations::session_cache::read(client, workspace),
        Err(codetether_api::conversations::session_cache::Error::InvalidPayload)
    ));
    let empty = session_sync::run(
        permit,
        &[],
        now,
        &mut store,
        session_sync::Caches {
            redis: Some(client),
            memory: Some(&memory),
        },
    )
    .unwrap();
    assert_eq!(empty.committed, 0);
    assert_eq!(store.calls, 2);
    assert!(
        codetether_api::conversations::session_cache::read(client, workspace)
            .unwrap()
            .is_none()
    );
    assert!(memory.snapshot(workspace).unwrap().is_none());
    // Rejected replacements preserve previous snapshots and accounting.
    let tiny = MemorySessions::new(1, 32).unwrap();
    let original = vec![Object::from([("id".into(), Value::String("small".into()))])];
    tiny.replace(workspace, &original).unwrap();
    let large = vec![Object::from([("id".into(), Value::String("x".repeat(80)))])];
    assert_eq!(tiny.replace(workspace, &large), Err(MemoryError::Capacity));
    assert_eq!(tiny.snapshot(workspace).unwrap(), Some(original.clone()));
    let foreign = vec![Object::from([
        ("id".into(), Value::String("s".into())),
        ("tenant_id".into(), Value::String("foreign".into())),
    ])];
    assert_eq!(
        tiny.replace(workspace, &foreign),
        Err(MemoryError::InvalidSession)
    );
    assert_eq!(tiny.snapshot(workspace).unwrap(), Some(original));
    tiny.replace(workspace, &[]).unwrap();
    assert!(tiny.snapshot(workspace).unwrap().is_none());
    let result = session_sync::run(
        permit,
        &large,
        now,
        &mut store,
        session_sync::Caches {
            memory: Some(&tiny),
            redis: Some(client),
        },
    )
    .unwrap();
    assert_eq!(result.committed, 1);
    assert_eq!(result.memory, Some(Err(MemoryError::Capacity)));
    assert_eq!(result.cache, Some(Ok(())));
    assert!(tiny.snapshot(workspace).unwrap().is_none());
    exercise_session_listing(workspace, client);
}

fn exercise_session_listing(
    workspace: &codetether_api::conversations::access::WorkspaceBinding,
    client: &codetether_api::redis::Client,
) {
    use codetether_api::conversations::session_listing::{
        self, Inputs, Page, Reader, Source, Unavailable,
    };
    let key = b"a2a:agent:workspaces:workspace:sessions";
    client.command(&[b"SET",key,br#"{"updated_at":"now","sessions":[{"id":"s","title":"worker","summary":{"worker":true}}]}"#]).unwrap();
    let inputs = Inputs {
        redis: Some(client),
        memory: None,
        agent: None,
        local: None,
    };
    let query = || Page {
        limit: 50,
        offset: 0,
        query: None,
    };
    let database = || {
        json::parse(r#"{"authorized":true,"sessions":[{"id":"s","workspace_id":"workspace","tenant_id":"t1","project_id":null,"directory":null,"title":"database","version":null,"summary":{"durable":true},"created_at":null,"updated_at":null},{"id":"durable-only","workspace_id":"workspace","project_id":null,"directory":null,"title":"persisted","version":null,"summary":{},"created_at":null,"updated_at":null}]}"#).unwrap()
    };
    {
        use codetether_api::{conversations::session_listing_http, http::Request};
        let mut request = Request {
            method: "GET".into(),
            target: "/v1/agent/workspaces/workspace/sessions?limit=1&q=worker".into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        };
        let sources = || Inputs {
            redis: Some(client),
            memory: None,
            agent: None,
            local: None,
        };
        let response =
            session_listing_http::handle(&request, workspace, sources(), |binding, limit| {
                assert_eq!(binding.id(), "workspace");
                assert_eq!(limit, 500);
                Ok(database())
            });
        assert_eq!(response.status, 200);
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(body["total"], Value::from(1_u64));
        assert_eq!(body["limit"], Value::from(1_u64));
        assert!(
            response
                .headers
                .contains(&("Cache-Control".into(), "no-store".into()))
        );
        let response =
            session_listing_http::handle(&request, workspace, sources(), |_, _| Err(Unavailable));
        assert_eq!(response.status, 200);
        assert!(
            response
                .headers
                .contains(&("X-CodeTether-Source-Errors".into(), "1".into()))
        );
        let response = session_listing_http::handle(&request, workspace, sources(), |_, _| {
            Ok(json::parse(r#"{"authorized":false,"sessions":[]}"#).unwrap())
        });
        assert_eq!(response.status, 403);
        for (method, target, expected) in [
            ("GET", "/v1/agent/workspaces/other/sessions", 403),
            ("POST", "/v1/agent/workspaces/workspace/sessions", 405),
            (
                "GET",
                "/v1/agent/workspaces/workspace/sessions?limit=bad",
                422,
            ),
            ("GET", "/v1/agent/workspaces/workspace/unknown", 404),
        ] {
            request.method = method.into();
            request.target = target.into();
            let response = session_listing_http::handle(&request, workspace, sources(), |_, _| {
                panic!("rejected requests must not query database")
            });
            assert_eq!(response.status, expected);
        }
    }
    let loaded = inputs
        .list(workspace, query(), |binding, limit| {
            assert_eq!(binding.id(), "workspace");
            assert_eq!(limit, 500);
            Ok(database())
        })
        .unwrap();
    assert!(loaded.degraded.is_empty());
    let Value::Object(page) = loaded.response else {
        panic!()
    };
    assert_eq!(page["total"], Value::from(2_u64));
    assert_eq!(page["source"], Value::String("worker_sync".into()));
    let Value::Array(rows) = &page["sessions"] else {
        panic!()
    };
    assert!(rows.iter().any(
        |v| matches!(v,Value::Object(o) if o.get("title")==Some(&Value::String("worker".into())))
    ));
    let degraded = inputs
        .list(workspace, query(), |_, _| Err(Unavailable))
        .unwrap();
    assert_eq!(degraded.degraded, vec![Source::Database]);
    assert!(matches!(
        inputs.list(workspace, query(), |_, _| Ok(json::parse(
            r#"{"authorized":false,"sessions":[]}"#
        )
        .unwrap())),
        Err(session_listing::Error::Database(_))
    ));
    client.command(&[b"SET", key, b"invalid"]).unwrap();
    let memory =
        codetether_api::conversations::session_memory::MemorySessions::new(2, 4096).unwrap();
    memory
        .replace(
            workspace,
            &[Object::from([(
                "id".into(),
                Value::String("memory".into()),
            )])],
        )
        .unwrap();
    let inputs = Inputs {
        memory: Some(&memory),
        ..inputs
    };
    let loaded = inputs
        .list(workspace, query(), |_, _| Err(Unavailable))
        .unwrap();
    assert_eq!(loaded.degraded, vec![Source::Redis, Source::Database]);
    struct Empty;
    impl Reader for Empty {
        fn read(
            &self,
            _: &codetether_api::conversations::access::WorkspaceBinding,
        ) -> Result<Option<Vec<Object>>, Unavailable> {
            Ok(Some(vec![]))
        }
    }
    let inputs = Inputs {
        redis: None,
        memory: None,
        agent: Some(&Empty),
        local: None,
    };
    let loaded = inputs
        .list(workspace, query(), |_, _| {
            panic!("empty agent should stop fallback")
        })
        .unwrap();
    let Value::Object(page) = loaded.response else {
        panic!()
    };
    assert_eq!(page["total"], Value::from(0_u64));
    assert_eq!(page["source"], Value::String("agent_api".into()));
    let inputs = Inputs {
        agent: None,
        ..inputs
    };
    assert!(matches!(
        inputs.list(workspace, query(), |_, _| Err(Unavailable)),
        Err(session_listing::Error::Unavailable)
    ));
}

fn exercise_local_resume(session: &codetether_api::conversations::access::SessionBinding<'_>) {
    use codetether_api::{
        conversations::{
            MessageIds, Resume,
            local_agent::LocalAgent,
            memory::MemoryHistory,
            message_write::{self, CommitError},
            resume_local as resume,
        },
        routing::Config,
        timestamp::Timestamp,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    struct Store {
        committed: Arc<AtomicBool>,
        fail: bool,
        calls: usize,
        activations: usize,
        fail_activation: bool,
        ids: Vec<String>,
    }
    impl message_write::Database for Store {
        fn commit_message(
            &mut self,
            sql: &str,
            parameters: &[Value],
        ) -> Result<Vec<String>, CommitError> {
            assert_eq!(sql, message_write::UPSERT_SQL);
            assert_eq!(parameters[1], Value::String("session".into()));
            self.calls += 1;
            let Value::String(id) = &parameters[0] else {
                panic!()
            };
            self.ids.push(id.clone());
            if self.fail {
                return Err(CommitError::OutcomeUnknown);
            }
            self.committed.store(true, Ordering::SeqCst);
            let Value::String(id) = &parameters[0] else {
                panic!()
            };
            Ok(vec![id.clone()])
        }
    }
    impl codetether_api::conversations::active_session::Database for Store {
        fn commit_active_session(
            &mut self,
            sql: &str,
            parameters: &[Value],
        ) -> Result<Vec<String>, CommitError> {
            assert!(self.committed.load(Ordering::SeqCst));
            assert_eq!(sql, codetether_api::conversations::active_session::SQL);
            assert_eq!(
                parameters,
                &[
                    Value::String("session".into()),
                    Value::String("workspace".into()),
                    Value::String("t1".into())
                ]
            );
            self.activations += 1;
            if self.fail_activation {
                return Err(CommitError::OutcomeUnknown);
            }
            Ok(vec!["workspace".into()])
        }
    }
    let committed = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let agent = LocalAgent::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let marker = committed.clone();
    let server = std::thread::spawn(move || {
        for expected in [
            "/session/session/init?directory=",
            "/session/session/message?directory=",
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = codetether_api::http::read_request(&mut BufReader::new(
                socket.try_clone().unwrap(),
            ))
            .unwrap();
            assert!(
                marker.load(Ordering::SeqCst),
                "agent request before confirmed history write"
            );
            assert_eq!(request.method, "POST");
            assert!(request.target.starts_with(expected));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        }
    });
    let memory = MemoryHistory::new(2, 4096).unwrap();
    let request = || Resume {
        workspace_id: session.workspace().id(),
        session_id: session.id(),
        prompt: Some("continue here"),
        agent: "build",
        model: None,
        model_ref: None,
        worker_personality: None,
    };
    let ids = || {
        Some(MessageIds {
            message: "resume-msg",
            part: "resume-part",
        })
    };
    let now = Timestamp::now_naive_utc().unwrap();
    let mut store = Store {
        committed,
        fail: true,
        calls: 0,
        activations: 0,
        fail_activation: false,
        ids: vec![],
    };
    let failed = resume::run(
        session,
        request(),
        ids(),
        &Config::default(),
        &now,
        resume::Services {
            agent: &agent,
            database: &mut store,
            memory: Some(&memory),
            redis: None,
        },
    );
    assert!(matches!(
        failed,
        Err(resume::Failure {
            error: resume::Error::Persistence(CommitError::OutcomeUnknown),
            prompt_committed: false,
            cache_errors: 0
        })
    ));
    assert!(memory.snapshot(session).unwrap().is_none());
    assert_eq!(store.calls, 1);
    assert_eq!(store.activations, 0);
    use codetether_api::{
        conversations::resume_local_http as resume_http, http::Request as HttpRequest,
    };
    let mut http_request = HttpRequest {
        method: "POST".into(),
        target: "/v1/agent/workspaces/workspace/sessions/session/resume".into(),
        headers: vec![],
        trailers: vec![],
        body: br#"{"prompt":"continue here"}"#.to_vec(),
    };
    let target = http_request.target.clone();
    for (method, path, body, status) in [
        ("GET", target.as_str(), "{}", 405),
        (
            "POST",
            "/v1/agent/workspaces/foreign/sessions/session/resume",
            "{}",
            403,
        ),
        ("POST", target.as_str(), "null", 422),
        (
            "POST",
            "/v1/agent/workspaces/workspace/sessions/session/other",
            "{}",
            404,
        ),
    ] {
        http_request.method = method.into();
        http_request.target = path.into();
        http_request.body = body.as_bytes().to_vec();
        let response = resume_http::handle(
            &http_request,
            session,
            &Config::default(),
            &now,
            resume::Services {
                agent: &agent,
                database: &mut store,
                memory: Some(&memory),
                redis: None,
            },
        );
        assert_eq!(response.status, status);
        assert_eq!(store.calls, 1);
        assert_eq!(store.activations, 0);
    }
    http_request.method = "POST".into();
    http_request.target = target;
    http_request.body = br#"{"prompt":"continue here"}"#.to_vec();
    store.fail = false;
    let completed = resume_http::handle(
        &http_request,
        session,
        &Config::default(),
        &now,
        resume::Services {
            agent: &agent,
            database: &mut store,
            memory: Some(&memory),
            redis: None,
        },
    );
    assert_eq!(completed.status, 200);
    assert_eq!(store.calls, 2);
    assert_eq!(store.activations, 1);
    assert_eq!(memory.snapshot(session).unwrap().unwrap().len(), 1);
    assert_eq!(json::parse(std::str::from_utf8(&completed.body).unwrap()).unwrap(), json::parse(r#"{"success":true,"message":"Session resumed","session_id":"session","active_session_id":"session","response":{}}"#).unwrap());
    server.join().unwrap();
    // The listener is now closed. A new operation commits its own prompt, then
    // reports the agent failure without retrying storage or hiding cache errors.
    let tiny = MemoryHistory::new(1, 1).unwrap();
    let failure = resume::run_with_generated_ids(
        session,
        request(),
        &Config::default(),
        &now,
        resume::Services {
            agent: &agent,
            database: &mut store,
            memory: Some(&tiny),
            redis: None,
        },
    );
    assert!(matches!(
        failure,
        Err(resume::Failure {
            error: resume::Error::Agent(_),
            prompt_committed: true,
            cache_errors: 1
        })
    ));
    assert_eq!(store.calls, 3);
    assert_eq!(store.activations, 1);
    assert_eq!(store.ids[2].len(), 36);
    assert!(store.ids[2].starts_with("msg_"));
    assert_eq!(&store.ids[2][16..17], "4");
    assert_ne!(store.ids[2], store.ids[1]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let init_agent =
        LocalAgent::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let init_server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let request =
            codetether_api::http::read_request(&mut BufReader::new(socket.try_clone().unwrap()))
                .unwrap();
        assert!(request.target.starts_with("/session/session/init?"));
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    store.fail_activation = true;
    http_request.body = b"{}".to_vec();
    let failed_activation = resume_http::handle(
        &http_request,
        session,
        &Config::default(),
        &now,
        resume::Services {
            agent: &init_agent,
            database: &mut store,
            memory: Some(&memory),
            redis: None,
        },
    );
    assert_eq!(failed_activation.status, 503);
    assert_eq!(json::parse(std::str::from_utf8(&failed_activation.body).unwrap()).unwrap(), json::parse(r#"{"success":false,"error":"session_activation_failed","prompt_committed":false,"agent_completed":true,"outcome_unknown":true,"cache_errors":0}"#).unwrap());
    assert_eq!(store.calls, 3, "no prompt must not write a message");
    assert_eq!(
        store.activations, 2,
        "activation must not retry on uncertain commit"
    );
    init_server.join().unwrap();
}

fn exercise_resume_task(session: &codetether_api::conversations::access::SessionBinding<'_>) {
    use codetether_api::{
        conversations::{self, message_write::CommitError, resume_task},
        routing::Config,
        timestamp::Timestamp,
    };
    struct Store {
        result: Result<Vec<String>, CommitError>,
        calls: usize,
    }
    impl resume_task::Database for Store {
        fn commit_resume_task(
            &mut self,
            sql: &str,
            parameters: &[Value],
        ) -> Result<Vec<String>, CommitError> {
            assert_eq!(sql, resume_task::SQL);
            assert_eq!(
                &parameters[..4],
                &[
                    Value::String("task".into()),
                    Value::String("session".into()),
                    Value::String("workspace".into()),
                    Value::String("t1".into())
                ]
            );
            self.calls += 1;
            self.result.clone()
        }
    }
    let now = Timestamp::now_naive_utc().unwrap();
    let mut plan = conversations::prepare_resume(
        &Config::default(),
        conversations::Resume {
            workspace_id: session.workspace().id(),
            session_id: session.id(),
            prompt: None,
            agent: "build",
            model: None,
            model_ref: None,
            worker_personality: None,
        },
        None,
        &now,
    )
    .unwrap();
    for result in [
        Err(CommitError::OutcomeUnknown),
        Ok(vec![]),
        Ok(vec!["other".into()]),
    ] {
        let mut store = Store { result, calls: 0 };
        let write = resume_task::prepare(session, &plan.task, "task", &now).unwrap();
        assert!(
            write
                .commit(&mut store, |_| -> Result<(), ()> {
                    panic!("unconfirmed task was published")
                })
                .is_err()
        );
        assert_eq!(store.calls, 1);
    }
    let mut store = Store {
        result: Ok(vec!["task".into()]),
        calls: 0,
    };
    let created = resume_task::prepare(session, &plan.task, "task", &now)
        .unwrap()
        .commit(&mut store, |task| {
            assert_eq!(task.id(), "task");
            assert_eq!(task.status(), codetether_api::execution::Status::Pending);
            Err("notification unavailable")
        })
        .unwrap();
    assert_eq!(store.calls, 1);
    assert_eq!(created.task.id(), "task");
    assert_eq!(created.publication, Err("notification unavailable"));
    plan.task
        .arguments
        .insert("codebase_id".into(), Value::String("other".into()));
    assert!(matches!(
        resume_task::prepare(session, &plan.task, "task", &now),
        Err(resume_task::Error::WrongScope)
    ));
}

fn exercise_remote_resume(session: &codetether_api::conversations::access::SessionBinding<'_>) {
    use codetether_api::{
        conversations::{
            Resume,
            message_write::{self, CommitError},
            resume_remote as remote, resume_task,
        },
        routing::Config,
        timestamp::Timestamp,
    };
    use std::{cell::RefCell, rc::Rc};
    struct Store {
        steps: Rc<RefCell<Vec<&'static str>>>,
        fail: &'static str,
        task_id: Option<String>,
    }
    impl message_write::Database for Store {
        fn commit_message(
            &mut self,
            sql: &str,
            parameters: &[Value],
        ) -> Result<Vec<String>, CommitError> {
            assert_eq!(sql, message_write::UPSERT_SQL);
            self.steps.borrow_mut().push("prompt");
            if self.fail == "prompt" {
                return Err(CommitError::OutcomeUnknown);
            }
            let Value::String(id) = &parameters[0] else {
                panic!()
            };
            assert!(id.starts_with("msg_"));
            Ok(vec![id.clone()])
        }
    }
    impl resume_task::Database for Store {
        fn commit_resume_task(
            &mut self,
            sql: &str,
            parameters: &[Value],
        ) -> Result<Vec<String>, CommitError> {
            assert_eq!(sql, resume_task::SQL);
            self.steps.borrow_mut().push("task");
            let Value::String(id) = &parameters[0] else {
                panic!()
            };
            self.task_id = Some(id.clone());
            if self.fail == "task" {
                return Err(CommitError::OutcomeUnknown);
            }
            Ok(vec![id.clone()])
        }
    }
    let now = Timestamp::now_naive_utc().unwrap();
    for (fail, prompt) in [
        ("prompt", Some("continue")),
        ("task", Some("continue")),
        ("none", Some("continue")),
        ("none", None),
    ] {
        let steps = Rc::new(RefCell::new(vec![]));
        let mut store = Store {
            steps: steps.clone(),
            fail,
            task_id: None,
        };
        let result = remote::run(
            session,
            Resume {
                workspace_id: session.workspace().id(),
                session_id: session.id(),
                prompt,
                agent: "build",
                model: None,
                model_ref: None,
                worker_personality: None,
            },
            &Config::default(),
            &now,
            remote::Services {
                database: &mut store,
                memory: None,
                redis: None,
            },
            |task| {
                assert_eq!(task.id().len(), 36);
                steps.borrow_mut().push("publish");
                Err("notification unavailable")
            },
        );
        match fail {
            "prompt" => {
                let failure = result.err().unwrap();
                assert!(!failure.prompt_committed);
                assert!(failure.task_id.is_none());
                assert_eq!(*steps.borrow(), ["prompt"]);
            }
            "task" => {
                let failure = result.err().unwrap();
                assert!(failure.prompt_committed);
                assert_eq!(failure.task_id, store.task_id);
                assert_eq!(
                    failure.error,
                    remote::Error::TaskCommit(CommitError::OutcomeUnknown)
                );
                assert_eq!(*steps.borrow(), ["prompt", "task"]);
            }
            _ => {
                let done = result.unwrap();
                assert_eq!(done.prompt_committed, prompt.is_some());
                assert_eq!(done.publication, Err("notification unavailable"));
                let Value::Object(response) = done.response else {
                    panic!()
                };
                assert_eq!(response["success"], Value::Bool(true));
                assert_eq!(response["task_id"], Value::String(store.task_id.unwrap()));
                assert_eq!(
                    response["active_session_id"],
                    Value::String("session".into())
                );
                let Value::Object(routing) = &response["routing"] else {
                    panic!()
                };
                assert!(!routing.contains_key("model_source"));
                assert_eq!(
                    *steps.borrow(),
                    if prompt.is_some() {
                        vec!["prompt", "task", "publish"]
                    } else {
                        vec!["task", "publish"]
                    }
                );
            }
        }
    }
    {
        use codetether_api::{
            conversations::resume_notify::Notifier,
            workers::{ConnectedRegistry, Profile, Registration},
        };
        let registry = ConnectedRegistry::new(3, 8).unwrap();
        let registration = |tenant: &str, id: &str| Registration {
            tenant: tenant.into(),
            id: id.into(),
            agent_name: "auditor".into(),
            codebases: vec!["workspace".into()],
            capabilities: vec!["persistent".into()],
        };
        let (_, own_stream) = registry
            .connect(registration("t1", "own"), &now, None)
            .unwrap();
        let (_, foreign_stream) = registry
            .connect(registration("t2", "foreign"), &now, None)
            .unwrap();
        let mut incapable = registration("t1", "incapable");
        incapable.capabilities.clear();
        let (_, incapable_stream) = registry.connect(incapable, &now, None).unwrap();
        let steps = Rc::new(RefCell::new(vec![]));
        let mut store = Store {
            steps: steps.clone(),
            fail: "none",
            task_id: None,
        };
        let profiles = |tenant: &str, slug: &str| {
            assert_eq!(tenant, "t1");
            assert_eq!(slug, "auditor");
            assert_eq!(
                *steps.borrow(),
                ["task"],
                "profile lookup must follow task commit"
            );
            let Value::Object(row) = json::parse(
                r#"{"allowed_tools":["read"],"allowed_paths":[],"allowed_namespaces":null}"#,
            )
            .unwrap() else {
                panic!()
            };
            Ok(Some(Profile::from_row(&row).unwrap()))
        };
        let owns = |tenant: &str, worker: &str, workspace: &str| -> Result<bool, ()> {
            Ok(tenant == "t1" && worker == "own" && workspace == "workspace")
        };
        let notifier = Notifier {
            registry: &registry,
            profiles: &profiles,
            owns: &owns,
        };
        use codetether_api::{conversations::resume_remote_http as http, http::Request};
        let mut request = Request {
            method: "POST".into(),
            target: "/v1/agent/workspaces/workspace/sessions/session/resume".into(),
            headers: vec![],
            trailers: vec![],
            body: br#"{"worker_personality":"auditor"}"#.to_vec(),
        };
        let target = request.target.clone();
        for (method, path, body, status) in [
            ("GET", target.as_str(), "{}", 405),
            (
                "POST",
                "/v1/agent/workspaces/foreign/sessions/session/resume",
                "{}",
                403,
            ),
            ("POST", target.as_str(), "null", 422),
        ] {
            request.method = method.into();
            request.target = path.into();
            request.body = body.as_bytes().to_vec();
            assert_eq!(
                http::handle(
                    &request,
                    session,
                    &Config::default(),
                    &now,
                    remote::Services {
                        database: &mut store,
                        memory: None,
                        redis: None
                    },
                    &notifier
                )
                .status,
                status
            );
            assert!(steps.borrow().is_empty());
        }
        request.method = "POST".into();
        request.target = target;
        request.body = br#"{"worker_personality":"auditor"}"#.to_vec();
        let completed = http::handle(
            &request,
            session,
            &Config::default(),
            &now,
            remote::Services {
                database: &mut store,
                memory: None,
                redis: None,
            },
            &notifier,
        );
        assert_eq!(completed.status, 200);
        assert!(
            !completed
                .headers
                .iter()
                .any(|(name, _)| name == "X-CodeTether-Notification-Errors")
        );
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&completed.body).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            body["task_id"],
            Value::String(store.task_id.clone().unwrap())
        );
        registry.remove("t1", "own").unwrap();
        registry.remove("t2", "foreign").unwrap();
        registry.remove("t1", "incapable").unwrap();
        let own = receive_resume_stream(own_stream);
        assert!(own.contains("event: task_available"));
        assert!(own.contains(store.task_id.as_ref().unwrap()));
        assert!(own.contains("persona_scoping"));
        assert!(own.contains("allowed_tools"));
        assert!(own.contains("read"));
        assert!(!receive_resume_stream(foreign_stream).contains("event: task_available"));
        assert!(!receive_resume_stream(incapable_stream).contains("event: task_available"));
        let unavailable = |_: &str, _: &str| Err(codetether_api::workers::ScopeError::Unavailable);
        let notifier = Notifier {
            registry: &registry,
            profiles: &unavailable,
            owns: &owns,
        };
        let queued = http::handle(
            &request,
            session,
            &Config::default(),
            &now,
            remote::Services {
                database: &mut store,
                memory: None,
                redis: None,
            },
            &notifier,
        );
        assert_eq!(
            queued.status, 200,
            "notification failure must not lose the committed task"
        );
        assert!(
            queued
                .headers
                .contains(&("X-CodeTether-Notification-Errors".into(), "1".into()))
        );
    }
}

fn receive_resume_stream(stream: codetether_api::http::events::EventStream) -> String {
    use codetether_api::http::{self, Outgoing, ServerConfig};
    use std::{
        io::Read,
        net::TcpStream,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let pending = Mutex::new(Some(stream));
    let server = std::thread::spawn(move || {
        http::serve(listener, ServerConfig::default(), shutdown, move |_| {
            Outgoing::Events(pending.lock().unwrap().take().unwrap())
        })
        .unwrap()
    });
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
        .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut output = String::new();
    socket.read_to_string(&mut output).unwrap();
    stop.store(true, Ordering::Release);
    server.join().unwrap();
    output
}

fn exercise_resume_target(session: &codetether_api::conversations::access::SessionBinding<'_>) {
    use codetether_api::conversations::resume_target::{self, Database, Error, Target};
    let mut row = Object::from([
        (
            "workspace_id".into(),
            Value::String(session.workspace().id().into()),
        ),
        (
            "tenant_id".into(),
            Value::String(session.workspace().tenant_id().into()),
        ),
        (
            "path".into(),
            Value::String(session.workspace().path().into()),
        ),
        ("worker_id".into(), Value::Null),
        ("agent_port".into(), Value::Null),
    ]);
    assert_eq!(resume_target::decode(session, &row), Ok(Target::Start));
    row.insert("agent_port".into(), Value::from(4312_i64));
    assert_eq!(
        resume_target::decode(session, &row),
        Ok(Target::Local { port: 4312 })
    );
    row.insert("worker_id".into(), Value::String("worker".into()));
    row.insert("worker_tenant_id".into(), Value::String("t1".into()));
    assert_eq!(
        resume_target::decode(session, &row),
        Ok(Target::Remote {
            worker_id: "worker".into()
        })
    );
    row.insert("worker_tenant_id".into(), Value::String("other".into()));
    assert_eq!(resume_target::decode(session, &row), Err(Error::WrongScope));
    row.insert("worker_id".into(), Value::Null);
    row.insert("agent_port".into(), Value::from(65536_i64));
    assert_eq!(
        resume_target::decode(session, &row),
        Err(Error::InvalidResponse)
    );
    row.insert("path".into(), Value::String("/changed".into()));
    assert_eq!(
        resume_target::decode(session, &row),
        Err(Error::ChangedWorkspace)
    );
    struct Missing;
    impl Database for Missing {
        fn read_resume_target(
            &self,
            sql: &str,
            parameters: &[Value],
        ) -> Result<Vec<Object>, Error> {
            assert_eq!(sql, resume_target::SQL);
            assert_eq!(
                parameters,
                &[
                    Value::String("session".into()),
                    Value::String("workspace".into()),
                    Value::String("t1".into())
                ]
            );
            Ok(vec![])
        }
    }
    assert_eq!(
        resume_target::resolve(session, &Missing),
        Err(Error::NotFound)
    );
}

fn exercise_current_a2a_policy(opa: &Opa) {
    use codetether_api::{
        policy::{
            access::{IdentityVerifier, ResourceResolver, ResourceScope, TaskResource},
            input::RoleConfig,
        },
        protocol::{
            rpc::tasks::{AccessError, TaskAccess},
            v1::{access::RequestPolicy, dispatch::Error},
        },
    };
    use std::cell::Cell;
    struct Identity {
        calls: Cell<usize>,
        role: &'static str,
        scopes: Option<Vec<&'static str>>,
    }
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            self.calls.set(self.calls.get() + 1);
            let mut user = Object::from([
                ("user_id".into(), Value::String("synthetic-user".into())),
                ("tenant_id".into(), Value::String("t1".into())),
                (
                    "roles".into(),
                    Value::Array(vec![Value::String(self.role.into())]),
                ),
                (
                    "auth_source".into(),
                    Value::String(
                        if self.scopes.is_some() {
                            "api_key"
                        } else {
                            "keycloak"
                        }
                        .into(),
                    ),
                ),
            ]);
            if let Some(scopes) = &self.scopes {
                user.insert(
                    "scopes".into(),
                    Value::Array(scopes.iter().map(|s| Value::String((*s).into())).collect()),
                );
            }
            Ok(user)
        }
    }
    struct Resources(Cell<usize>);
    impl ResourceResolver for Resources {
        fn resolve(&self, id: &str) -> Result<TaskResource, AccessError> {
            self.0.set(self.0.get() + 1);
            Ok(TaskResource {
                id: id.into(),
                scope: ResourceScope::Tenant(if id == "foreign" { "t2" } else { "t1" }.into()),
                owner_id: Some("synthetic-user".into()),
            })
        }
    }
    let roles = RoleConfig::default();
    let identity = Identity {
        calls: Cell::new(0),
        role: "viewer",
        scopes: None,
    };
    let resources = Resources(Cell::new(0));
    let policy = RequestPolicy::new(&identity, &resources, opa, &roles);
    assert_eq!(
        policy.check("tasks:read", "own"),
        Err(AccessError::Unauthenticated)
    );
    assert_eq!(resources.0.get(), 0);
    assert_eq!(policy.authorize("GetTask", Some("t1")), Ok(()));
    assert_eq!(policy.check("tasks:read", "own"), Ok(()));
    assert_eq!(
        identity.calls.get(),
        1,
        "resource checks use the same verified identity"
    );
    assert_eq!(
        policy.check("tasks:read", "foreign"),
        Err(AccessError::Forbidden)
    );
    assert_eq!(
        policy.check("tasks:write", "own"),
        Err(AccessError::Forbidden)
    );
    assert_eq!(policy.authorize("CancelTask", None), Err(Error::Forbidden));
    assert_eq!(
        policy.check("tasks:read", "own"),
        Err(AccessError::Unauthenticated),
        "failed authorization must clear earlier access"
    );
    assert_eq!(policy.authorize("SendMessage", None), Err(Error::Forbidden));
    assert_eq!(
        policy.authorize("GetTask", Some("t2")),
        Err(Error::Forbidden)
    );
    let editor = Identity {
        calls: Cell::new(0),
        role: "editor",
        scopes: None,
    };
    let policy = RequestPolicy::new(&editor, &resources, opa, &roles);
    assert_eq!(policy.authorize("SendMessage", None), Ok(()));
    assert_eq!(policy.authorize("CancelTask", Some("t1")), Ok(()));
    assert_eq!(policy.check("tasks:write", "own"), Ok(()));
    let key = Identity {
        calls: Cell::new(0),
        role: "editor",
        scopes: Some(vec!["tasks:read"]),
    };
    let policy = RequestPolicy::new(&key, &resources, opa, &roles);
    assert_eq!(policy.authorize("GetTask", None), Ok(()));
    assert_eq!(policy.authorize("SendMessage", None), Err(Error::Forbidden));
    #[cfg(unix)]
    {
        use codetether_api::{
            http::{Header, Request},
            protocol::v1::{self, dispatch, stored_services::StoredServices},
            tasks::{RedisTaskStore, TaskService},
            timestamp::Timestamp,
        };
        let redis = redis_support::Redis::start(None);
        let tasks = TaskService::new(RedisTaskStore::new(redis.client()));
        let now = Timestamp::now_naive_utc().unwrap();
        tasks.create("own".into(), None, None, &now).unwrap();
        let policy = RequestPolicy::new(&editor, &resources, opa, &roles);
        let mut authorize =
            |_: &Request, method: &str, tenant: Option<&str>| policy.authorize(method, tenant);
        let mut submit = |_: &v1::SendMessageRequest| -> Result<dispatch::Sent, Error> {
            panic!("no submission expected")
        };
        let mut services = StoredServices {
            tasks: &tasks,
            access: &policy,
            now: &now,
            authorize_request: &mut authorize,
            submit: &mut submit,
        };
        let mut request = Request { method: "POST".into(), target: "/a2a/jsonrpc".into(),
            headers: vec![Header { name: "content-type".into(), value: b"application/json".to_vec() }, Header { name: "a2a-version".into(), value: b"1.0".to_vec() }],
            trailers: vec![], body: br#"{"jsonrpc":"2.0","id":1,"method":"CancelTask","params":{"id":"own","tenant":"t2"}}"#.to_vec() };
        assert_eq!(dispatch::handle(&request, &mut services).status, 403);
        assert_eq!(
            tasks.get("own").unwrap().unwrap().status.as_str(),
            "pending"
        );
        request.body = br#"{"jsonrpc":"2.0","id":2,"method":"CancelTask","params":{"id":"own","tenant":"t1"}}"#.to_vec();
        let response = dispatch::handle(&request, &mut services);
        assert_eq!(response.status, 200);
        assert_eq!(
            tasks.get("own").unwrap().unwrap().status.as_str(),
            "cancelled"
        );
    }
}

fn exercise_stream_policy(opa: std::sync::Arc<Opa>) {
    use codetether_api::{
        policy::{access::{IdentityVerifier, ResourceResolver, ResourceScope, TaskResource}, input::RoleConfig},
        protocol::{rpc::tasks::{AccessError, TaskAccess}, v1::{stream_access::StreamPolicy, dispatch::Error}},
    };
    use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}};
    struct Identity(Mutex<Result<Object, AccessError>>);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> { self.0.lock().unwrap().clone() }
    }
    struct Resources { foreign: AtomicBool, calls: AtomicUsize }
    impl ResourceResolver for Resources {
        fn resolve(&self, id: &str) -> Result<TaskResource, AccessError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(TaskResource { id: id.into(), scope: ResourceScope::Tenant(if self.foreign.load(Ordering::SeqCst) { "t2" } else { "t1" }.into()), owner_id: Some("synthetic-user".into()) })
        }
    }
    let Value::Object(user) = json::parse(r#"{"user_id":"synthetic-user","tenant_id":"t1","auth_source":"api_key","roles":["editor"],"scopes":["tasks:execute"]}"#).unwrap() else { panic!() };
    let identity = Arc::new(Identity(Mutex::new(Ok(user.clone()))));
    let resources = Arc::new(Resources { foreign: AtomicBool::new(false), calls: AtomicUsize::new(0) });
    let roles = Arc::new(RoleConfig::default());
    let policy = Arc::new(StreamPolicy::authorize(identity.clone(), resources.clone(), opa.clone(), roles.clone(), "SendStreamingMessage", Some("t1")).unwrap());
    assert_eq!(policy.check("tasks:read", "own"), Err(AccessError::Forbidden), "execution scope alone never permits streamed reads");
    assert_eq!(policy.check("tasks:write", "own"), Err(AccessError::Forbidden));
    let mut readable = user.clone();
    readable.insert("scopes".into(), json::parse(r#"["tasks:execute","tasks:read"]"#).unwrap());
    *identity.0.lock().unwrap() = Ok(readable.clone());
    let owned = policy.clone();
    assert_eq!(std::thread::spawn(move || owned.check("tasks:read", "own")).join().unwrap(), Ok(()));
    resources.foreign.store(true, Ordering::SeqCst);
    assert_eq!(policy.check("tasks:read", "own"), Err(AccessError::Forbidden));
    resources.foreign.store(false, Ordering::SeqCst);
    for field in ["user_id", "tenant_id", "auth_source", "spiffe_id"] {
        let mut switched = readable.clone();
        switched.insert(field.into(), Value::String("different".into()));
        *identity.0.lock().unwrap() = Ok(switched);
        let before = resources.calls.load(Ordering::SeqCst);
        assert_eq!(policy.check("tasks:read", "own"), Err(AccessError::Unauthenticated));
        assert_eq!(resources.calls.load(Ordering::SeqCst), before);
    }
    *identity.0.lock().unwrap() = Err(AccessError::Unauthenticated);
    assert_eq!(policy.check("tasks:read", "own"), Err(AccessError::Unauthenticated));
    *identity.0.lock().unwrap() = Ok(user);
    assert_eq!(policy.check("tasks:read", "own"), Err(AccessError::Forbidden), "scope revocation is live");
    assert!(matches!(StreamPolicy::authorize(identity.clone(), resources.clone(), opa.clone(), roles.clone(), "SendStreamingMessage", Some("t2")), Err(Error::Forbidden)));
    assert!(matches!(StreamPolicy::authorize(identity, resources, opa, roles, "GetTask", Some("t1")), Err(Error::InvalidParams)));
}

fn exercise_mcp_dispatch(opa: &Opa) {
    use codetether_api::{
        http::{Header, Request},
        mcp::{self, Discovery, dispatch::Endpoint},
        policy::{access::IdentityVerifier, input::RoleConfig},
        protocol::rpc::tasks::AccessError,
    };
    use std::cell::Cell;
    struct Identity(Result<Object, AccessError>, Cell<usize>);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            self.1.set(self.1.get() + 1);
            self.0.clone()
        }
    }
    fn request(method: &str) -> Request {
        let body = format!(r#"{{"jsonrpc":"2.0","id":9,"method":"{method}","params":{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}},"io.modelcontextprotocol/clientInfo":{{"name":"admin","version":"1","tenant_id":"forged"}}}}{}}}}}"#,
            if method == "tools/call" { r#", "name":"synthetic""# } else { "" });
        let mut headers = vec![
            Header { name: "Content-Type".into(), value: b"application/json".to_vec() },
            Header { name: "MCP-Protocol-Version".into(), value: mcp::VERSION.as_bytes().to_vec() },
            Header { name: "Mcp-Method".into(), value: method.as_bytes().to_vec() },
        ];
        if method == "tools/call" { headers.push(Header { name: "Mcp-Name".into(), value: b"synthetic".to_vec() }); }
        Request { method: "POST".into(), target: "/mcp".into(), headers, trailers: vec![], body: body.into_bytes() }
    }
    let discovery = Discovery { name: "private-discovery".into(), version: "test".into(), capabilities: Object::new(), instructions: None };
    let roles = RoleConfig::default();
    for (source, role, scopes, method, status) in [
        ("keycloak", "viewer", None, "server/discover", 403),
        ("keycloak", "viewer", None, "tools/list", 403),
        ("keycloak", "viewer", Some("mcp:read"), "server/discover", 200),
        ("keycloak", "viewer", Some("mcp:read"), "tools/list", 200),
        ("keycloak", "viewer", Some("mcp:write"), "tools/call", 403),
        ("spiffe", "viewer", None, "server/discover", 200),
        ("spiffe", "viewer", None, "tools/list", 200),
        ("spiffe", "viewer", None, "tools/call", 403),
        ("api_key", "admin", Some("mcp:read"), "tools/call", 403),
        ("api_key", "admin", Some("mcp:read"), "tools/list", 200),
        ("api_key", "admin", Some("mcp:write"), "tools/call", 200),
        ("api_key", "admin", Some("tasks:read"), "server/discover", 403),
        ("keycloak", "viewer", None, "missing/method", 404),
    ] {
        let mut user = Object::from([
            ("user_id".into(), Value::String("verified-user".into())),
            ("tenant_id".into(), Value::String("verified-tenant".into())),
            ("roles".into(), Value::Array(vec![Value::String(role.into())])),
            ("auth_source".into(), Value::String(source.into())),
        ]);
        if let Some(scope) = scopes { user.insert("scopes".into(), Value::Array(vec![Value::String(scope.into())])); }
        let identity = Identity(Ok(user), Cell::new(0));
        let endpoint = Endpoint { identity: &identity, opa, roles: &roles, discovery: &discovery, allowed_origins: &[] };
        let called = Cell::new(false);
        let response = endpoint.handle(&request(method), |call, context| {
            called.set(true);
            assert_eq!(call.method, method);
            assert_eq!(context["tenant_id"], Value::String("verified-tenant".into()));
            assert_eq!(context["user_id"], Value::String("verified-user".into()));
            Ok(Object::from([("resultType".into(), Value::String("complete".into()))]))
        });
        assert_eq!(response.status, status, "{source} {role} {scopes:?} {method}");
        assert_eq!(called.get(), status == 200 && method != "server/discover");
        assert_eq!(identity.1.get(), 1);
        if status != 200 { assert!(!String::from_utf8(response.body).unwrap().contains("private-discovery")); }
    }
    for (identity_result, status) in [(Err(AccessError::Unauthenticated), 401), (Err(AccessError::Unavailable), 503), (Ok(Object::new()), 403)] {
        let identity = Identity(identity_result, Cell::new(0));
        let endpoint = Endpoint { identity: &identity, opa, roles: &roles, discovery: &discovery, allowed_origins: &[] };
        let response = endpoint.handle(&request("tools/call"), |_, _| panic!("invalid identity reached handler"));
        assert_eq!(response.status, status);
        let mut malformed = request("tools/call");
        malformed.headers.retain(|h| h.name != "Mcp-Method");
        assert_eq!(endpoint.handle(&malformed, |_, _| panic!("invalid transport reached handler")).status, 400);
        assert_eq!(identity.1.get(), 1, "invalid transport must not invoke verifier");
    }
}

fn exercise_mcp_execution_endpoint(opa: &Opa) {
    use codetether_api::{
        execution::{AgentTask, repository::{Repository, Error}},
        http::{Header, Request},
        mcp::{Discovery, dispatch::Endpoint},
        policy::{access::{IdentityVerifier, ResourceResolver, ResourceScope, TaskResource}, input::RoleConfig},
        protocol::rpc::tasks::AccessError,
        timestamp::Timestamp,
    };
    use std::cell::{Cell, RefCell};
    struct Identity { user: Object, calls: Cell<usize> }
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            self.calls.set(self.calls.get() + 1);
            assert_eq!(self.calls.get(), 1, "one credential verification per HTTP request");
            Ok(self.user.clone())
        }
    }
    struct Store { tasks: RefCell<Vec<AgentTask>>, reads: Cell<usize>, writes: Cell<usize>, resolutions: Cell<usize> }
    impl Repository for Store {
        fn get(&self, id: &str) -> Result<Option<AgentTask>, Error> {
            self.reads.set(self.reads.get() + 1);
            Ok(self.tasks.borrow().iter().find(|t| t.id() == id).cloned())
        }
        fn list(&self) -> Result<Vec<AgentTask>, Error> { self.reads.set(self.reads.get() + 1); Ok(self.tasks.borrow().clone()) }
        fn cancel_pending(&self, id: &str, now: &Timestamp) -> Result<Option<AgentTask>, Error> {
            self.writes.set(self.writes.get() + 1);
            let mut tasks = self.tasks.borrow_mut();
            let Some(task) = tasks.iter_mut().find(|t| t.id() == id) else { return Ok(None) };
            if !task.cancel_pending(now) { return Err(Error::NotCancelable); }
            Ok(Some(task.clone()))
        }
    }
    impl ResourceResolver for Store {
        fn resolve(&self, id: &str) -> Result<TaskResource, AccessError> {
            self.resolutions.set(self.resolutions.get() + 1);
            Ok(TaskResource { id: id.into(), scope: ResourceScope::Tenant(if id == "foreign" { "t2" } else { "t1" }.into()), owner_id: Some("user".into()) })
        }
    }
    let now = Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap();
    let discovery = Discovery { name: "CodeTether".into(), version: "test".into(), capabilities: Object::from([("tools".into(), Value::Object(Object::new()))]), instructions: None };
    let roles = RoleConfig::default();
    for (name, id, scopes, status, reads, writes) in [
        ("get_task", "own", vec!["mcp:write", "tasks:read"], 200, 1, 0),
        ("get_task", "foreign", vec!["mcp:write", "tasks:read"], 403, 0, 0),
        ("get_task", "own", vec!["mcp:write"], 403, 0, 0),
        ("get_task", "own", vec!["tasks:read"], 403, 0, 0),
        ("cancel_task", "own", vec!["mcp:write", "tasks:write"], 200, 0, 1),
        ("cancel_task", "foreign", vec!["mcp:write", "tasks:write"], 403, 0, 0),
        ("cancel_task", "own", vec!["mcp:write", "tasks:read"], 403, 0, 0),
        ("list_tasks", "", vec!["mcp:write", "tasks:read"], 200, 1, 0),
    ] {
        let records = ["own", "foreign"].into_iter().map(|id| AgentTask::from_row(&Object::from([("id".into(), Value::String(id.into()))]), &now).unwrap()).collect();
        let storage = Store { tasks: RefCell::new(records), reads: Cell::new(0), writes: Cell::new(0), resolutions: Cell::new(0) };
        let identity = Identity { user: Object::from([
            ("user_id".into(), Value::String("user".into())),
            ("tenant_id".into(), Value::String("t1".into())),
            ("auth_source".into(), Value::String("api_key".into())),
            ("roles".into(), json::parse(r#"["editor"]"#).unwrap()),
            ("scopes".into(), Value::Array(scopes.iter().map(|s| Value::String((*s).into())).collect())),
        ]), calls: Cell::new(0) };
        let args = if id.is_empty() { "{}".into() } else { format!(r#"{{"task_id":"{id}"}}"#) };
        let body = format!(r#"{{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{{"name":"{name}","arguments":{args},"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}},"io.modelcontextprotocol/clientInfo":{{"name":"admin","version":"1","tenant_id":"t2"}}}}}}}}"#);
        let request = Request { method: "POST".into(), target: "/mcp".into(), trailers: vec![], body: body.into_bytes(), headers: vec![
            Header { name: "Content-Type".into(), value: b"application/json".to_vec() },
            Header { name: "Accept".into(), value: b"application/json, text/event-stream".to_vec() },
            Header { name: "MCP-Protocol-Version".into(), value: b"2026-07-28".to_vec() },
            Header { name: "Mcp-Method".into(), value: b"tools/call".to_vec() },
            Header { name: "Mcp-Name".into(), value: name.as_bytes().to_vec() },
        ] };
        let endpoint = Endpoint { identity: &identity, opa, roles: &roles, discovery: &discovery, allowed_origins: &[] };
        let response = endpoint.handle_execution(&request, &storage, &now);
        assert_eq!(response.status, status, "{name} {id} {scopes:?}");
        assert_eq!(storage.reads.get(), reads); assert_eq!(storage.writes.get(), writes);
        assert_eq!(identity.calls.get(), 1);
        let text = String::from_utf8(response.body).unwrap();
        assert!(!text.contains("foreign"), "foreign execution must not be disclosed");
        if name == "list_tasks" { assert!(text.contains("own")); assert!(text.contains("\"count\":1")); }
        if writes == 1 { assert!(text.contains("cancelled")); }
        if !scopes.contains(&"mcp:write") { assert_eq!(storage.resolutions.get(), 0); }
    }
}

#[cfg(unix)]
fn exercise_admin_queue_access(opa: &Opa) {
    use codetether_api::{
        http::Request,
        policy::{access::IdentityVerifier, input::RoleConfig},
        postgres::{queue_admin, loop_http::Services, usage::Config},
        protocol::rpc::tasks::AccessError,
    };
    struct Identity(Object);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> { Ok(self.0.clone()) }
    }
    let database = Config::from_url("postgresql://unused@127.0.0.1:1/unused", Duration::from_millis(50)).unwrap();
    let roles = RoleConfig::default();
    for (role, source, scopes, expected) in [
        ("admin", "keycloak", vec![], 405),
        ("a2a-admin", "keycloak", vec![], 405),
        ("operator", "keycloak", vec![], 403),
        ("viewer", "keycloak", vec![], 403),
        ("admin", "api_key", vec!["queue:read"], 403),
        ("admin", "api_key", vec!["admin:access"], 405),
    ] {
        let identity = Identity(Object::from([
            ("user_id".into(), Value::String("verified-user".into())),
            ("tenant_id".into(), Value::String("tenant".into())),
            ("roles".into(), Value::Array(vec![Value::String(role.into())])),
            ("auth_source".into(), Value::String(source.into())),
            ("scopes".into(), Value::Array(scopes.into_iter().map(|s|Value::String(s.into())).collect())),
        ]));
        let request = Request { method: "POST".into(), target: queue_admin::PATH.into(), headers: vec![], trailers: vec![], body: vec![] };
        let response = queue_admin::handle(&request, &identity, Services { database: &database, opa, roles: &roles });
        assert_eq!(response.status, expected, "{role}/{source}");
    }
}

fn exercise_native_provenance(opa:&Opa) {
    let mut request=input("viewer","tasks:read","t1","keycloak",&[]);
    let valid=json::parse(r#"{"ap_origin":{"intent_hash":"intent"},"ap_inputs":[],"ap_delegation":{"chain":[{"capability":{"root":true}},{"capability":{"operations":["tasks:read"]}}]},"ap_runtime":{"service":"test"},"ap_output":{"action":"tasks:read"}}"#).unwrap();
    request.insert("provenance".into(),valid);
    // Caller-provided local verdicts are replaced, in either direction.
    request.insert("native_provenance_allowed".into(),Value::Bool(false));
    assert_eq!(opa.evaluate(Rule::Access,&request),Ok(true));
    let Value::Object(mut p)=request.remove("provenance").unwrap() else {panic!()};
    p.insert("ap_delegation".into(),json::parse(r#"{"chain":[{"capability":{"operations":["tasks:read"]}},{"capability":{"root":true,"operations":[]}}]}"#).unwrap());
    request.insert("provenance".into(),Value::Object(p));
    request.insert("native_provenance_allowed".into(),Value::Bool(true));
    assert_eq!(opa.evaluate(Rule::Access,&request),Ok(false));
    assert_eq!(opa.evaluate(Rule::Authorization,&request),Ok(false));
    request.insert("action".into(),Value::String("health".into()));
    assert_eq!(opa.evaluate(Rule::Authorization,&request),Ok(true));
    request.insert("action".into(),Value::String("tasks:read".into()));
    request.insert("provenance".into(),Value::String("malformed".into()));
    assert_eq!(opa.evaluate(Rule::Access,&request),Ok(false));
}
