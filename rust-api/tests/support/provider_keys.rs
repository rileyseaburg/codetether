use codetether_api::{
    http::{Header, Request},
    json::{self, Object, Value},
    policy::{Opa, Rule, access::IdentityVerifier, input::RoleConfig},
    postgres::provider_keys,
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
    vault::Store,
};
use std::{
    cell::Cell,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Identity<'a> {
    tenant: &'a str,
    user: &'a str,
    role: &'a str,
    revoke: bool,
    calls: Cell<u32>,
}
impl IdentityVerifier for Identity<'_> {
    fn verify(&self) -> Result<Object, AccessError> {
        let call = self.calls.get();
        self.calls.set(call + 1);
        if self.revoke && call > 0 {
            return Err(AccessError::Forbidden);
        }
        Ok(Object::from([
            ("tenant_id".into(), Value::String(self.tenant.into())),
            ("user_id".into(), Value::String(self.user.into())),
            (
                "roles".into(),
                Value::Array(vec![Value::String(self.role.into())]),
            ),
            ("auth_source".into(), Value::String("keycloak".into())),
        ]))
    }
}
pub fn exercise(store: &Store) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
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
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let opa = Opa::new(address).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while opa.evaluate(Rule::Access, &Object::new()).is_err() {
        assert!(Instant::now() < deadline);
        assert!(process.0.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    let roles = RoleConfig::default();
    exercise_probe(&opa, &roles);
    let now = Timestamp::now_naive_utc().unwrap();
    let call =
        |method: &str, path: &str, body: &str, tenant: &str, user: &str, role: &str, revoke| {
            let r = provider_keys::handle(
                &Request {
                    method: method.into(),
                    target: path.into(),
                    headers: vec![Header {
                        name: "content-type".into(),
                        value: b"application/json".to_vec(),
                    }],
                    trailers: vec![],
                    body: body.as_bytes().to_vec(),
                },
                &Identity {
                    tenant,
                    user,
                    role,
                    revoke,
                    calls: Cell::new(0),
                },
                &opa,
                &roles,
                Some(store),
                &now,
            );
            (r.status, String::from_utf8(r.body).unwrap())
        };
    let path = provider_keys::PATH;
    let payload = r#"{"provider_id":"openai","api_key":"private-provider-key","provider_name":"My OpenAI","base_url":"https://api.example.test/v1"}"#;
    assert_eq!(
        call("POST", path, payload, "t1", "u1", "viewer", false).0,
        403
    );
    assert_eq!(
        call("POST", path, payload, "t1", "u1", "editor", true).0,
        403
    );
    assert_eq!(
        call("POST", path, payload, "t1", "u1", "editor", false).0,
        200
    );
    let (status, body) = call("GET", path, "", "t1", "u1", "editor", false);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("My OpenAI"));
    assert!(!body.contains("private-provider-key"));
    assert!(!body.contains("example.test"));
    for (tenant, user) in [("t2", "u1"), ("t1", "u2")] {
        let (status, body) = call("GET", path, "", tenant, user, "admin", false);
        assert_eq!(status, 200);
        let Value::Object(body) = json::parse(&body).unwrap() else {
            panic!()
        };
        assert_eq!(body["keys"], Value::Array(vec![]));
    }
    assert_eq!(
        call(
            "DELETE",
            "/v1/agent/api-keys/openai",
            "",
            "t2",
            "u1",
            "admin",
            false
        )
        .0,
        404
    );
    assert_eq!(
        call(
            "DELETE",
            "/v1/agent/api-keys/openai",
            "",
            "t1",
            "u1",
            "editor",
            false
        )
        .0,
        403
    );
    assert_eq!(
        call(
            "POST",
            path,
            &payload.replace("private-provider-key", "replacement-key"),
            "t1",
            "u1",
            "editor",
            false
        )
        .0,
        200
    );
    assert_eq!(call("GET", path, "", "t1", "u1", "editor", true).0, 403);
    assert_eq!(
        call(
            "DELETE",
            "/v1/agent/api-keys/openai",
            "",
            "t1",
            "u1",
            "admin",
            false
        )
        .0,
        200
    );
    assert!(
        call("GET", path, "", "t1", "u1", "editor", false)
            .1
            .contains("\"keys\":[]")
    );
    assert_eq!(
        call("POST", path, payload, "t1", "u1", "editor", false).0,
        200
    );
    for bad in [
        r#"{"provider_id":"../other","api_key":"x"}"#,
        r#"{"provider_id":"openai","api_key":"x","tenant_id":"t2"}"#,
        r#"{"provider_id":"openai","api_key":"x","base_url":"http://insecure.test"}"#,
        r#"{"provider_id":"openai","api_key":"\r\nInjected"}"#,
    ] {
        assert_eq!(call("POST", path, bad, "t1", "u1", "editor", false).0, 422);
    }
    assert_eq!(
        call(
            "GET",
            "/v1/agent/api-keys?user_id=u2",
            "",
            "t1",
            "u1",
            "editor",
            false
        )
        .0,
        422
    );
    assert_eq!(call("GET", path, "", "", "u1", "admin", false).0, 403);
    assert_eq!(
        call(
            "DELETE",
            "/v1/agent/api-keys/openai",
            "",
            "t1",
            "u1",
            "admin",
            false
        )
        .0,
        200
    );
    let digest = codetether_api::forgejo::review_evidence::digest(br#"["t1","u1"]"#);
    let key = format!("provider-keys/{digest}/openai");
    let version = store.current(&key, || true).unwrap().unwrap();
    let wrong = Object::from([
        ("tenant_id".into(), Value::String("t2".into())),
        ("user_id".into(), Value::String("u1".into())),
        ("provider_id".into(), Value::String("openai".into())),
    ]);
    store
        .write(&key, &wrong, version.number(), || true)
        .unwrap();
    assert_eq!(call("GET", path, "", "t1", "u1", "admin", false).0, 403);
    assert_eq!(
        call("POST", path, payload, "t1", "u1", "admin", false).0,
        403
    );
    assert_eq!(
        call(
            "DELETE",
            "/v1/agent/api-keys/openai",
            "",
            "t1",
            "u1",
            "admin",
            false
        )
        .0,
        403
    );
    exercise_import(store);
}

fn exercise_import(store: &Store) {
    use codetether_api::postgres::provider_keys::import::{self, Import, Outcome};
    let data = Object::from([
        ("provider_id".into(), Value::String("deepseek".into())),
        ("user_id".into(), Value::String("legacy-user".into())),
        ("api_key".into(), Value::String("legacy-secret-key".into())),
        (
            "provider_name".into(),
            Value::String("Legacy DeepSeek".into()),
        ),
        (
            "updated_at".into(),
            Value::String("2026-01-01T00:00:00Z".into()),
        ),
    ]);
    let source = store
        .write("a2a/users/legacy-user/api-keys/deepseek", &data, 0, || true)
        .unwrap();
    let source_ref = source.reference();
    let request = |apply| Import {
        legacy_prefix: "a2a/users",
        source_version: &source_ref,
        tenant: "import-tenant",
        user: "legacy-user",
        provider: "deepseek",
        apply,
    };
    let preview = import::run(store, request(false), || true).unwrap();
    assert_eq!(preview.outcome, Outcome::Preview);
    let destination = store.resolve(&preview.destination).unwrap();
    assert!(store.read(&destination, || true).unwrap().is_none());
    assert!(matches!(
        import::run(store, request(true), || false),
        Err(codetether_api::vault::Error::Forbidden)
    ));
    let result = import::run(store, request(true), || true).unwrap();
    assert_eq!(result.outcome, Outcome::Imported);
    assert_eq!(result.destination, preview.destination);
    assert_eq!(store.read(&source, || true).unwrap().unwrap().data(), &data);
    let saved = store.read(&destination, || true).unwrap().unwrap();
    assert_eq!(
        saved.data()["tenant_id"],
        Value::String("import-tenant".into())
    );
    assert_eq!(
        saved.data()["api_key"],
        Value::String("legacy-secret-key".into())
    );
    assert_eq!(
        import::run(store, request(true), || true).unwrap().outcome,
        Outcome::AlreadyPresent
    );
    let mut checks = 0;
    let uncertain = import::run(
        store,
        Import {
            tenant: "import-uncertain",
            ..request(true)
        },
        || {
            checks += 1;
            checks < 7
        },
    );
    assert!(matches!(
        uncertain,
        Err(codetether_api::vault::Error::Unknown)
    ));
    assert_eq!(
        import::run(
            store,
            Import {
                tenant: "import-uncertain",
                ..request(true)
            },
            || true
        )
        .unwrap()
        .outcome,
        Outcome::AlreadyPresent
    );
    let mut newer = data.clone();
    newer.insert("api_key".into(), Value::String("rotated-legacy-key".into()));
    let next = store
        .write("a2a/users/legacy-user/api-keys/deepseek", &newer, 1, || {
            true
        })
        .unwrap();
    assert_eq!(
        import::run(store, request(false), || true).unwrap().outcome,
        Outcome::AlreadyPresent
    );
    let next_ref = next.reference();
    assert!(matches!(
        import::run(
            store,
            Import {
                source_version: &next_ref,
                ..request(true)
            },
            || true
        ),
        Err(codetether_api::vault::Error::Rejected(409))
    ));
    store.delete(&destination, || true).unwrap();
    assert!(matches!(
        import::run(store, request(true), || true),
        Err(codetether_api::vault::Error::Rejected(409))
    ));
    assert!(store.read(&source, || true).unwrap().is_some());
    let collision = store
        .write("a2a/users/legacy_user/api-keys/deepseek", &data, 0, || true)
        .unwrap();
    let collision_ref = collision.reference();
    assert!(matches!(
        import::run(
            store,
            Import {
                source_version: &collision_ref,
                user: "legacy/user",
                ..request(false)
            },
            || true
        ),
        Err(codetether_api::vault::Error::Forbidden)
    ));
}

fn exercise_probe(opa: &Opa, roles: &RoleConfig) {
    use codetether_api::{
        http::{self},
        postgres::provider_keys::probe,
    };
    use std::io::{BufReader, Write};
    for (status, upstream, success, tested) in [
        (200, r#"{"data":[]}"#, true, true),
        (401, r#"{"error":"entered-secret-key"}"#, false, true),
        (302, "entered-secret-key", false, true),
        (200, r#"{"unexpected":"entered-secret-key"}"#, false, true),
        (0, "", false, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let raw = format!(
            r#"[{{"provider_id":"openai","base_url":"https://example.test/v1","default":true,"address":"{address}","path":"/v1/models","auth":"bearer","response_field":"data"}}]"#
        );
        let config = probe::Config::parse(&raw).unwrap();
        let call = |role, revoke, body: &str| {
            probe::handle(
                &Request {
                    method: "POST".into(),
                    target: probe::PATH.into(),
                    headers: vec![Header {
                        name: "content-type".into(),
                        value: b"application/json".to_vec(),
                    }],
                    trailers: vec![],
                    body: body.as_bytes().to_vec(),
                },
                &Identity {
                    tenant: "t1",
                    user: "u1",
                    role,
                    revoke,
                    calls: Cell::new(0),
                },
                opa,
                roles,
                Some(&config),
            )
        };
        let body = r#"{"provider_id":"openai","api_key":"entered-secret-key"}"#;
        assert_eq!(call("viewer", false, body).status, 403);
        assert_eq!(call("editor", true, body).status, 403);
        let unsupported = call(
            "editor",
            false,
            r#"{"provider_id":"openai","api_key":"entered-secret-key","base_url":"https://other.test/v1"}"#,
        );
        assert_eq!(unsupported.status, 200);
        assert!(
            String::from_utf8(unsupported.body)
                .unwrap()
                .contains("\"tested\":false")
        );
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
        listener.set_nonblocking(false).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(request.target, "/v1/models");
            assert!(request.body.is_empty());
            assert!(
                request
                    .headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case("authorization")
                        && h.value == b"Bearer entered-secret-key")
            );
            if status != 0 {
                write!(stream,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{upstream}",upstream.len()).unwrap();
            }
        });
        let response = call("editor", false, body);
        server.join().unwrap();
        assert_eq!(response.status, 200);
        let text = String::from_utf8(response.body).unwrap();
        assert!(!text.contains("entered-secret-key"));
        let Value::Object(result) = json::parse(&text).unwrap() else {
            panic!()
        };
        assert_eq!(result["success"], Value::Bool(success));
        assert_eq!(result["tested"], Value::Bool(tested));
        // Invalid and duplicate routes must never silently choose a destination.
        assert!(
            probe::Config::parse(&raw.replace(&address.to_string(), "192.0.2.1:443")).is_none()
        );
        let entry = &raw[1..raw.len() - 1];
        assert!(probe::Config::parse(&format!("[{entry},{entry}]")).is_none());
        assert!(probe::Config::parse(&raw.replace("bearer", "arbitrary-header")).is_none());
    }
}
