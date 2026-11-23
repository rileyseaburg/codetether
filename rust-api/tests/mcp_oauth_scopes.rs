use codetether_api::{
    http::{Header, Request},
    json::{self, Object, Value},
    mcp::{Discovery, dispatch::Endpoint},
    policy::{Opa, Rule, access::IdentityVerifier, input::RoleConfig},
    protocol::rpc::tasks::AccessError,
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
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
#[test]
fn dispatcher_enforces_oauth_scopes_before_invoking_tools() {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    drop(socket);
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
    let discovery = Discovery {
        name: "test".into(),
        version: "1".into(),
        capabilities: Object::new(),
        instructions: None,
    };
    let roles = RoleConfig::default();
    for (scopes, role, method, expected) in [
        (vec![], "admin", "tools/call", 403),
        (vec!["mcp:read"], "editor", "tools/call", 403),
        (vec!["mcp:*"], "admin", "tools/call", 403),
        (vec!["mcp:write"], "editor", "tools/call", 200),
        (vec!["mcp:write"], "viewer", "tools/call", 403),
        (vec![], "admin", "server/discover", 403),
        (vec!["mcp:read"], "viewer", "server/discover", 200),
    ] {
        let identity = Verified(Object::from([
            ("user_id".into(), Value::String("user".into())),
            ("tenant_id".into(), Value::String("tenant".into())),
            (
                "roles".into(),
                Value::Array(vec![Value::String(role.into())]),
            ),
            ("auth_source".into(), Value::String("keycloak".into())),
            (
                "scopes".into(),
                Value::Array(
                    scopes
                        .into_iter()
                        .map(|s| Value::String(s.into()))
                        .collect(),
                ),
            ),
        ]));
        let mut params=Object::from([("_meta".into(),json::parse(r#"{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#).unwrap())]);
        let mut headers = vec![
            Header {
                name: "content-type".into(),
                value: b"application/json".into(),
            },
            Header {
                name: "mcp-protocol-version".into(),
                value: b"2026-07-28".into(),
            },
            Header {
                name: "mcp-method".into(),
                value: method.as_bytes().into(),
            },
        ];
        if method == "tools/call" {
            params.insert("name".into(), Value::String("task".into()));
            headers.push(Header {
                name: "mcp-name".into(),
                value: b"task".into(),
            });
        }
        let request = Request {
            method: "POST".into(),
            target: "/mcp".into(),
            headers,
            trailers: vec![],
            body: json::encode(&Value::Object(Object::from([
                ("jsonrpc".into(), Value::String("2.0".into())),
                ("id".into(), Value::from(1u64)),
                ("method".into(), Value::String(method.into())),
                ("params".into(), Value::Object(params)),
            ])))
            .into_bytes(),
        };
        let invoked = Cell::new(false);
        let response = Endpoint {
            identity: &identity,
            opa: &opa,
            roles: &roles,
            discovery: &discovery,
            allowed_origins: &[],
        }
        .handle(&request, |_, _| {
            invoked.set(true);
            Ok(Object::from([(
                "resultType".into(),
                Value::String("complete".into()),
            )]))
        });
        assert_eq!(
            response.status,
            expected,
            "{role} {method}: {}",
            String::from_utf8_lossy(&response.body)
        );
        assert_eq!(invoked.get(), expected == 200 && method == "tools/call");
    }
}
