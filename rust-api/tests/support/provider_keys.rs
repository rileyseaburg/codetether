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
}
