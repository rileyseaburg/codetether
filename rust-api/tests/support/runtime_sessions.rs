use super::Database;
use codetether_api::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Opa, access::IdentityVerifier, input::RoleConfig},
    postgres::{loop_http::Services, runtime_sessions, usage::Config},
    protocol::rpc::tasks::AccessError,
};
use std::cell::Cell;
struct Identity {
    tenant: &'static str,
    revoke: bool,
    calls: Cell<u32>,
}
impl IdentityVerifier for Identity {
    fn verify(&self) -> Result<Object, AccessError> {
        let n = self.calls.get();
        self.calls.set(n + 1);
        if self.revoke && n > 0 {
            return Err(AccessError::Forbidden);
        }
        Ok(Object::from([
            ("user_id".into(), Value::String("reader".into())),
            ("tenant_id".into(), Value::String(self.tenant.into())),
            (
                "roles".into(),
                Value::Array(vec![Value::String("viewer".into())]),
            ),
            ("auth_source".into(), Value::String("keycloak".into())),
        ]))
    }
}
fn decode(r: &Response) -> Object {
    let Value::Object(o) = json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap() else {
        panic!()
    };
    o
}
pub(super) fn exercise(db: &Database, config: &Config, opa: &Opa) {
    let mut c = db.connect();
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('runtime-tenant','runtime-test'),('runtime-other','runtime-foreign'); INSERT INTO workspaces(id,name,path,tenant_id) VALUES('runtime-workspace','Own','/own','runtime-tenant'),('runtime-foreign','Foreign','/private','runtime-other'); INSERT INTO sessions(id,workspace_id,tenant_id,project_id,title,created_at,updated_at) VALUES('runtime-one','runtime-workspace','runtime-tenant','runtime-project','One','2026-01-01Z','2026-01-02Z'),('runtime-two','runtime-workspace',NULL,'runtime-project','Two','2026-01-01Z','2026-01-01Z'),('runtime-poison','runtime-workspace','runtime-other','runtime-project','Secret','2026-01-01Z','2026-01-01Z'),('runtime-secret','runtime-foreign','runtime-other','runtime-project','Secret','2026-01-01Z','2026-01-01Z'); INSERT INTO session_messages(id,session_id,role,content,tokens,created_at) VALUES('runtime-message','runtime-one','user','Hello from durable storage','{\"total\":7}','2026-01-01Z'),('runtime-secret-message','runtime-secret','user','Private text','{}','2026-01-01Z')").unwrap();
    let roles = RoleConfig::default();
    let call = |path: &str, tenant, revoke| {
        runtime_sessions::handle(
            &Request {
                method: "GET".into(),
                target: format!("/v1/agent/runtime/{path}"),
                headers: vec![],
                trailers: vec![],
                body: vec![],
            },
            &Identity {
                tenant,
                revoke,
                calls: Cell::new(0),
            },
            Services {
                database: config,
                opa,
                roles: &roles,
            },
        )
    };
    let response = call("status", "runtime-tenant", false);
    assert_eq!(response.status, 200, "{:?}", decode(&response));
    let body = decode(&response);
    assert_eq!(body["projects"], Value::from(1u64));
    assert_eq!(body["sessions"], Value::from(2u64));
    assert_eq!(body["storage_path"], Value::Null);
    let response = call("projects", "runtime-tenant", false);
    assert_eq!(response.status, 200);
    let body = decode(&response);
    let Value::Array(projects) = &body["projects"] else {
        panic!()
    };
    assert_eq!(projects.len(), 1);
    assert!(!json::encode(&Value::Object(body)).contains("/private"));
    let response = call(
        "sessions?project_id=runtime-project&limit=1&offset=0",
        "runtime-tenant",
        false,
    );
    assert_eq!(response.status, 200, "{:?}", decode(&response));
    let body = decode(&response);
    assert_eq!(body["total"], Value::from(2u64));
    let Value::Array(sessions) = &body["sessions"] else {
        panic!()
    };
    assert_eq!(sessions.len(), 1);
    let Value::Object(session) = &sessions[0] else {
        panic!()
    };
    assert_eq!(session["id"], Value::String("runtime-one".into()));
    assert!(matches!(session["created_at"], Value::Number(_)));
    let response = call("sessions/runtime-one", "runtime-tenant", false);
    assert_eq!(response.status, 200);
    assert_eq!(decode(&response)["session"], Value::Object(session.clone()));
    let response = call("sessions/runtime-one/messages", "runtime-tenant", false);
    assert_eq!(response.status, 200, "{:?}", decode(&response));
    let body = decode(&response);
    assert_eq!(body["total"], Value::from(1u64));
    let Value::Array(messages) = &body["messages"] else {
        panic!()
    };
    let Value::Object(message) = &messages[0] else {
        panic!()
    };
    assert_eq!(message["tokens"], Value::from(7u64));
    assert_eq!(
        message["content"],
        Value::String("Hello from durable storage".into())
    );
    for path in [
        "sessions/runtime-secret",
        "sessions/runtime-secret/messages",
        "sessions/runtime-poison",
        "sessions/runtime-secret/parts",
    ] {
        assert_eq!(call(path, "runtime-tenant", false).status, 404);
    }
    assert_eq!(
        call("sessions/runtime-one/parts", "runtime-tenant", false).status,
        410
    );
    for path in [
        "status",
        "projects",
        "sessions",
        "sessions/runtime-one",
        "sessions/runtime-one/messages",
    ] {
        assert_eq!(call(path, "runtime-tenant", true).status, 403);
    }
    for path in [
        "sessions?limit=0",
        "sessions?offset=-1",
        "sessions?limit=1&limit=2",
        "sessions/runtime-one/messages?unknown=x",
        "sessions/..%2Fprivate/messages",
    ] {
        assert_eq!(call(path, "runtime-tenant", false).status, 422);
    }
    let status_call = |path: &str, method: &str, revoke: bool| {
        codetether_api::postgres::agent_status::handle(
            &Request {
                method: method.into(),
                target: path.into(),
                headers: vec![],
                trailers: vec![],
                body: vec![],
            },
            &Identity {
                tenant: "runtime-tenant",
                revoke,
                calls: Cell::new(0),
            },
            Services {
                database: config,
                opa,
                roles: &roles,
            },
        )
    };
    let response = status_call("/v1/agent/status", "GET", false);
    assert_eq!(response.status, 200, "{:?}", decode(&response));
    let status = decode(&response);
    assert_eq!(status["registered_workspaces"], Value::from(1u64));
    assert_eq!(status["agent_binary"], Value::Null);
    assert_eq!(status["auto_start"], Value::Bool(false));
    let response = status_call("/v1/agent/database/status", "GET", false);
    assert_eq!(response.status, 200);
    let status = decode(&response);
    let Value::Object(stats) = &status["stats"] else {
        panic!()
    };
    assert_eq!(stats["workspaces"], Value::from(1u64));
    assert_eq!(stats["sessions"], Value::from(2u64));
    assert!(!status.contains_key("pool_size"));
    for path in ["/v1/agent/status", "/v1/agent/database/status"] {
        assert_eq!(status_call(path, "GET", true).status, 403);
        assert_eq!(status_call(path, "POST", false).status, 405);
        assert_eq!(
            status_call(&format!("{path}?x=y"), "GET", false).status,
            422
        );
    }
    for path in [
        "/v1/agent/database/sessions",
        "/v1/agent/database/workspaces",
        "/v1/agent/database/workers",
        "/v1/agent/database/workspaces/deduplicate",
    ] {
        assert!(codetether_api::postgres::agent_status::recognizes(path));
        let response = status_call(path, "POST", false);
        assert_eq!(response.status, 410);
        assert!(decode(&response).contains_key("replacement"));
        assert_eq!(status_call(path, "GET", true).status, 403);
    }
    assert_eq!(c.query("SELECT count(*)::text FROM workspaces WHERE id IN ('runtime-workspace','runtime-foreign')", &[]).unwrap().rows[0][0].as_deref(), Some("2"));
    c.batch(r#"INSERT INTO workers(worker_id,name,tenant_id,models) VALUES
        ('rest-model-own','Own worker','runtime-tenant','[{"id":"test/model","name":"Test model","provider":"Test"}]'),
        ('rest-model-foreign','Secret worker','runtime-other','[{"id":"secret/model"}]')"#).unwrap();
    let models = |path: &str, method: &str, revoke| {
        codetether_api::postgres::mcp_models::handle(
            &Request {
                method: method.into(),
                target: path.into(),
                headers: vec![],
                trailers: vec![],
                body: vec![],
            },
            &Identity {
                tenant: "runtime-tenant",
                revoke,
                calls: Cell::new(0),
            },
            Services {
                database: config,
                opa,
                roles: &roles,
            },
        )
    };
    for path in ["/v1/agent/models", "/v1/monitor/models"] {
        let response = models(path, "GET", false);
        assert_eq!(response.status, 200);
        let body = decode(&response);
        assert_eq!(body["default"], Value::String("test/model".into()));
        assert_eq!(body["total"], Value::from(1u64));
        let encoded = json::encode(&Value::Object(body));
        assert!(encoded.contains("Own worker"));
        assert!(!encoded.contains("secret/model"));
        assert_eq!(models(path, "GET", true).status, 403);
        assert_eq!(models(path, "POST", false).status, 405);
        assert_eq!(
            models(&format!("{path}?tenant_id=runtime-other"), "GET", false).status,
            422
        );
    }
    c.batch("DELETE FROM workers WHERE worker_id IN ('rest-model-own','rest-model-foreign')")
        .unwrap();
    let empty = models("/v1/agent/models", "GET", false);
    assert_eq!(empty.status, 200);
    assert_eq!(decode(&empty)["default"], Value::Null);
    let providers = |target: &str, method: &str, revoke| {
        codetether_api::postgres::provider_catalog::handle(
            &Request {
                method: method.into(),
                target: target.into(),
                headers: vec![],
                trailers: vec![],
                body: vec![],
            },
            &Identity {
                tenant: "runtime-tenant",
                revoke,
                calls: Cell::new(0),
            },
            Services {
                database: config,
                opa,
                roles: &roles,
            },
        )
    };
    let path = "/v1/agent/providers";
    let response = providers(path, "GET", false);
    assert_eq!(response.status, 200);
    let body = decode(&response);
    assert_eq!(
        body["source"],
        Value::String("supported_configurations".into())
    );
    let Value::Array(items) = &body["providers"] else {
        panic!()
    };
    assert_eq!(items.len(), 11);
    for item in items {
        let Value::Object(item) = item else { panic!() };
        assert!(matches!(item.get("id"), Some(Value::String(s)) if !s.is_empty()));
        assert!(matches!(item.get("name"), Some(Value::String(s)) if !s.is_empty()));
        assert!(matches!(
            item.get("requires_base_url"),
            Some(Value::Bool(_))
        ));
        assert!(!item.contains_key("api_key"));
        assert!(!item.contains_key("configured"));
    }
    assert_eq!(providers(path, "GET", true).status, 403);
    assert_eq!(providers(path, "POST", false).status, 405);
    assert_eq!(
        providers("/v1/agent/providers?user_id=other", "GET", false).status,
        422
    );
    assert_eq!(
        codetether_api::postgres::vault_status::handle(
            &Request {
                method: "GET".into(),
                target: "/v1/agent/vault/status".into(),
                headers: vec![],
                trailers: vec![],
                body: vec![]
            },
            &Identity {
                tenant: "runtime-tenant",
                revoke: false,
                calls: Cell::new(0)
            },
            Services {
                database: config,
                opa,
                roles: &roles
            },
            None,
        )
        .status,
        403
    );
    struct CredentialReader(Identity);
    impl IdentityVerifier for CredentialReader {
        fn verify(&self) -> Result<Object, AccessError> {
            let mut user = self.0.verify()?;
            user.insert(
                "roles".into(),
                Value::Array(vec![Value::String("editor".into())]),
            );
            Ok(user)
        }
    }
    let vault_status = |path: &str, method: &str, tenant| {
        codetether_api::postgres::vault_status::handle(
            &Request {
                method: method.into(),
                target: path.into(),
                headers: vec![],
                trailers: vec![],
                body: vec![],
            },
            &CredentialReader(Identity {
                tenant,
                revoke: false,
                calls: Cell::new(0),
            }),
            Services {
                database: config,
                opa,
                roles: &roles,
            },
            None,
        )
    };
    assert_eq!(
        vault_status("/v1/agent/vault/status", "GET", "runtime-tenant").status,
        503
    );
    assert_eq!(
        vault_status("/v1/agent/vault/status", "GET", "").status,
        403
    );
    assert_eq!(
        vault_status("/v1/agent/vault/status", "POST", "runtime-tenant").status,
        405
    );
    assert_eq!(
        vault_status(
            "/v1/agent/vault/status?address=evil",
            "GET",
            "runtime-tenant"
        )
        .status,
        422
    );
    let storage = codetether_api::postgres::workspace_download::Config::new(
        codetether_api::object_storage::Signer::new(
            "https://storage.example.test",
            "us-east-1",
            "fixture-access",
            "fixture-secret",
            None,
        )
        .unwrap(),
        "workspace-bucket".into(),
        300,
    )
    .unwrap();
    let signing_time = codetether_api::timestamp::Timestamp::from_value(&Value::String(
        "2026-11-23T01:02:03+01:00".into(),
    ))
    .unwrap();
    let download = |path: &str, method: &str, revoke| {
        codetether_api::postgres::workspace_download::handle(
            &Request {
                method: method.into(),
                target: path.into(),
                headers: vec![],
                trailers: vec![],
                body: vec![],
            },
            &Identity {
                tenant: "runtime-tenant",
                revoke,
                calls: Cell::new(0),
            },
            Services {
                database: config,
                opa,
                roles: &roles,
            },
            Some(&storage),
            &signing_time,
        )
    };
    let path = "/v1/agent/workspaces/runtime-workspace/download";
    let response = download(path, "GET", false);
    assert_eq!(response.status, 200);
    let body = decode(&response);
    assert_eq!(body["expires_in"], Value::from(300u64));
    assert_eq!(body["object_existence_verified"], Value::Bool(false));
    let Value::String(url) = &body["url"] else {
        panic!()
    };
    assert!(url.starts_with(
        "https://storage.example.test/workspace-bucket/workspaces/runtime-workspace.tar.gz?"
    ));
    assert!(url.contains("X-Amz-Date=20261123T000203Z"));
    assert!(url.contains("X-Amz-Signature="));
    assert!(!url.contains("fixture-secret"));
    assert_eq!(download(path, "GET", true).status, 403);
    assert_eq!(download(path, "POST", false).status, 405);
    assert_eq!(
        download(&format!("{path}?stream=true"), "GET", false).status,
        410
    );
    assert_eq!(
        download(&format!("{path}?stream=false"), "GET", false).status,
        200
    );
    assert_eq!(
        download(&format!("{path}?tenant_id=runtime-other"), "GET", false).status,
        422
    );
    assert_eq!(
        download(
            "/v1/agent/workspaces/runtime-foreign/download",
            "GET",
            false
        )
        .status,
        404
    );
    c.batch("UPDATE workspaces SET minio_path='workspaces/runtime-foreign.tar.gz' WHERE id='runtime-workspace'").unwrap();
    let rejected = download(path, "GET", false);
    assert_eq!(rejected.status, 409);
    assert!(!decode(&rejected).contains_key("url"));

    c.batch("UPDATE workspaces SET minio_path=NULL,last_sync_at=NULL WHERE id='runtime-workspace'")
        .unwrap();

    let upload = |target: &str, body: &str, revoke: bool| {
        codetether_api::postgres::workspace_upload::handle(
            &Request {
                method: "POST".into(),
                target: target.into(),
                headers: vec![codetether_api::http::Header {
                    name: "content-type".into(),
                    value: b"application/json".to_vec(),
                }],
                trailers: vec![],
                body: body.as_bytes().to_vec(),
            },
            &CredentialReader(Identity {
                tenant: "runtime-tenant",
                revoke,
                calls: Cell::new(0),
            }),
            Services {
                database: config,
                opa,
                roles: &roles,
            },
            Some(&storage),
            &signing_time,
        )
    };
    let upload_path = "/v1/agent/workspaces/runtime-workspace/upload";
    let response = upload(upload_path, r#"{"size_bytes":123}"#, false);
    assert_eq!(response.status, 200, "{:?}", decode(&response));
    let body = decode(&response);
    assert_eq!(body["completed"], Value::Bool(false));
    assert_eq!(body["method"], Value::String("PUT".into()));
    assert_eq!(body["expires_in"], Value::from(300u64));
    let Value::String(url) = &body["url"] else {
        panic!()
    };
    assert!(url.starts_with(
        "https://storage.example.test/workspace-bucket/workspaces/runtime-workspace.tar.gz?"
    ));
    assert!(url.contains("X-Amz-SignedHeaders=content-length%3Bcontent-type%3Bhost"));
    let Value::Object(headers) = &body["headers"] else {
        panic!()
    };
    assert_eq!(headers["Content-Length"], Value::String("123".into()));
    assert_eq!(
        headers["Content-Type"],
        Value::String("application/gzip".into())
    );
    assert_eq!(
        upload(upload_path, r#"{"size_bytes":123}"#, true).status,
        403
    );
    assert_eq!(
        upload(
            "/v1/agent/workspaces/runtime-foreign/upload",
            r#"{"size_bytes":123}"#,
            false
        )
        .status,
        404
    );
    for body in [
        r#"{"size_bytes":0}"#,
        r#"{"size_bytes":524288001}"#,
        r#"{"size_bytes":-1}"#,
        r#"{"size_bytes":1.5}"#,
        r#"{"size_bytes":1,"key":"foreign"}"#,
    ] {
        assert_eq!(upload(upload_path, body, false).status, 422);
    }
    c.batch("DO $$ BEGIN IF EXISTS(SELECT 1 FROM workspaces WHERE id='runtime-workspace' AND (last_sync_at IS NOT NULL OR minio_path IS NOT NULL)) THEN RAISE EXCEPTION 'upload capability changed workspace'; END IF; END $$").unwrap();
    let sync = |path: &str, body: &str, reply: Option<&'static str>, revoke: bool| {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            time::Duration,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let gateway = codetether_api::http::client::object_head::Gateway::new(
            listener.local_addr().unwrap(),
            "https://storage.example.test",
            "test-gateway",
        )
        .unwrap();
        let thread=reply.map(|reply| std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+Duration::from_secs(10);
            let mut stream=loop {
                match listener.accept() {
                    Ok((s,_))=>break s,
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock && std::time::Instant::now()<deadline=>std::thread::sleep(Duration::from_millis(10)),
                    Err(e)=>panic!("missing HEAD: {e}"),
                }
            };
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader=BufReader::new(&mut stream);
            let mut first=String::new(); reader.read_line(&mut first).unwrap();
            assert!(first.starts_with("HEAD https://storage.example.test/workspace-bucket/workspaces/runtime-workspace.tar.gz?"));
            loop { let mut line=String::new(); assert!(reader.read_line(&mut line).unwrap()>0); if line=="\r\n" {break;} }
            stream.write_all(reply.as_bytes()).unwrap();
        }));
        let response = codetether_api::postgres::workspace_sync::handle(
            &Request {
                method: "POST".into(),
                target: path.into(),
                headers: vec![codetether_api::http::Header {
                    name: "content-type".into(),
                    value: b"application/json".to_vec(),
                }],
                trailers: vec![],
                body: body.as_bytes().to_vec(),
            },
            &CredentialReader(Identity {
                tenant: "runtime-tenant",
                revoke,
                calls: Cell::new(0),
            }),
            Services {
                database: config,
                opa,
                roles: &roles,
            },
            Some(&storage),
            Some(&gateway),
            &signing_time,
        );
        if let Some(thread) = thread {
            thread.join().unwrap();
        }
        response
    };
    let path = "/v1/agent/workspaces/runtime-workspace/sync";
    let body = r#"{"size_bytes":123,"etag":"\"fixture\"","files_changed":2}"#;
    const GOOD: &str = "HTTP/1.1 200 OK\r\nContent-Length: 123\r\nETag: \"fixture\"\r\n\r\n";
    assert_eq!(sync(path, body, Some(GOOD), true).status, 403);
    assert_eq!(
        sync(
            path,
            body,
            Some("HTTP/1.1 200 OK\r\nContent-Length: 122\r\nETag: \"fixture\"\r\n\r\n"),
            false
        )
        .status,
        409
    );
    assert_eq!(
        sync(
            path,
            body,
            Some("HTTP/1.1 200 OK\r\nContent-Length: 123\r\nETag: \"different\"\r\n\r\n"),
            false
        )
        .status,
        409
    );
    assert_eq!(
        sync(
            path,
            body,
            Some("HTTP/1.1 404 Missing\r\nContent-Length: 0\r\n\r\n"),
            false
        )
        .status,
        409
    );
    assert_eq!(
        sync(
            "/v1/agent/workspaces/runtime-foreign/sync",
            body,
            None,
            false
        )
        .status,
        404
    );
    assert_eq!(sync(path, r#"{"size_bytes":123}"#, None, false).status, 422);
    c.batch("DO $$ BEGIN IF EXISTS(SELECT 1 FROM workspaces WHERE id='runtime-workspace' AND last_sync_at IS NOT NULL) THEN RAISE EXCEPTION 'failed sync changed timestamp'; END IF; END $$").unwrap();
    let response = sync(path, body, Some(GOOD), false);
    assert_eq!(response.status, 200, "{:?}", decode(&response));
    assert_eq!(decode(&response)["acknowledged"], Value::Bool(true));
    c.batch("DO $$ BEGIN IF NOT EXISTS(SELECT 1 FROM workspaces WHERE id='runtime-workspace' AND last_sync_at IS NOT NULL AND minio_path='workspaces/runtime-workspace.tar.gz') THEN RAISE EXCEPTION 'sync not persisted'; END IF; END $$").unwrap();
    c.batch("DELETE FROM workspaces WHERE id IN ('runtime-workspace','runtime-foreign'); DELETE FROM tenants WHERE id IN ('runtime-tenant','runtime-other')").unwrap();
}
