use codetether_api::{
    json::{self, Value},
    marketing::spotless::{self, Error, Gateway},
};
#[test]
fn all_marketing_tools_preserve_legacy_requests() {
    let Value::Array(cases) =
        json::parse(include_str!("fixtures/spotless_legacy_requests.json")).unwrap()
    else {
        panic!()
    };
    assert_eq!(cases.len(), 54);
    for case in cases {
        let Value::Object(case) = case else { panic!() };
        let Value::String(name) = &case["name"] else {
            panic!()
        };
        let Value::Object(args) = &case["arguments"] else {
            panic!()
        };
        let Value::Array(requests) = &case["requests"] else {
            panic!()
        };
        let Value::Object(expected) = &requests[0] else {
            panic!()
        };
        let planned = spotless::plan(name, args).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(
            expected["gateway"],
            Value::String(
                match planned.gateway {
                    Gateway::Orpc => "orpc",
                    Gateway::Rust => "rust",
                }
                .into()
            ),
            "{name}"
        );
        assert_eq!(
            expected["method"],
            Value::String(planned.method.into()),
            "{name}"
        );
        assert_eq!(expected["path"], Value::String(planned.path), "{name}");
        assert_eq!(
            expected["body"],
            Value::Object(planned.body),
            "{name} {args:?}"
        );
        assert_eq!(planned.activate_on_success, requests.len() == 2, "{name}");
    }
}
#[test]
fn marketing_requests_reject_injection_and_bound_queries() {
    let parse = |s| {
        let Value::Object(v) = json::parse(s).unwrap() else {
            panic!()
        };
        v
    };
    for (name, args) in [
        ("spotless_sync_google_metrics", r#"{"tenant_id":"other"}"#),
        ("spotless_get_top_creatives", r#"{"limit":0}"#),
        ("spotless_get_top_creatives", r#"{"limit":1001}"#),
        (
            "spotless_get_channel_performance",
            r#"{"channel":"../../admin"}"#,
        ),
        ("spotless_generate_creative", r#"{"concept":" "}"#),
        ("spotless_create_custom_audience", r#"{"name":"Audience"}"#),
        ("spotless_get_conversion_attribution", r#"{}"#),
    ] {
        assert_eq!(
            spotless::plan(name, &parse(args)),
            Err(Error::InvalidArguments),
            "{name}"
        );
    }
    let request = spotless::plan(
        "spotless_get_trash_zone_zips",
        &parse(r#"{"zone_ids":["a&admin=true","b/c"]}"#),
    )
    .unwrap();
    assert_eq!(
        request.path,
        "/api/trash-zones/zip-codes?zones=a%26admin%3Dtrue,b%2Fc"
    );
}

#[test]
fn activation_preserves_created_id_and_rechecks_authorization() {
    use codetether_api::{
        http::client::ClientResponse,
        json::Object,
        marketing::spotless::{
            Plan,
            execute::{self, Outcome, Transport, TransportError},
        },
    };
    use std::cell::RefCell;
    struct Upstream {
        calls: RefCell<Vec<Plan>>,
        fail: bool,
    }
    impl Transport for Upstream {
        fn send(&self, p: &Plan) -> Result<ClientResponse, TransportError> {
            self.calls.borrow_mut().push(p.clone());
            if self.calls.borrow().len() == 2 && self.fail {
                return Err(TransportError);
            }
            Ok(ClientResponse {
                status: 201,
                body: br#"{"success":true,"id":"new-automation"}"#.to_vec(),
            })
        }
    }
    let args = Object::from([("name".into(), Value::String("Welcome".into()))]);
    let upstream = Upstream {
        calls: RefCell::new(vec![]),
        fail: true,
    };
    let execution =
        execute::execute(&upstream, "spotless_create_automation", &args, || true).unwrap();
    let Outcome::Success(Value::Object(created)) = execution.initial else {
        panic!()
    };
    assert_eq!(created["id"], Value::String("new-automation".into()));
    assert_eq!(execution.activation, Some(Outcome::Unknown));
    assert_eq!(upstream.calls.borrow().len(), 2);
    assert_eq!(
        upstream.calls.borrow()[1].path,
        "/orpc/automations/updateStatus"
    );
    upstream.calls.borrow_mut().clear();
    let mut checks = 0;
    let execution = execute::execute(&upstream, "spotless_create_automation", &args, || {
        checks += 1;
        checks == 1
    })
    .unwrap();
    assert!(matches!(execution.initial, Outcome::Success(_)));
    assert_eq!(execution.activation, Some(Outcome::Forbidden));
    assert_eq!(upstream.calls.borrow().len(), 1);
    upstream.calls.borrow_mut().clear();
    let execution =
        execute::execute(&upstream, "spotless_create_automation", &args, || false).unwrap();
    assert_eq!(execution.initial, Outcome::Forbidden);
    assert!(execution.activation.is_none());
    assert!(upstream.calls.borrow().is_empty());
    let mut args = args;
    args.insert("auto_activate".into(), Value::Bool(false));
    let execution =
        execute::execute(&upstream, "spotless_create_automation", &args, || true).unwrap();
    assert!(execution.activation.is_none());
    assert_eq!(upstream.calls.borrow().len(), 1);
}

#[test]
fn explicit_gateways_preserve_get_body_and_credentials() {
    use codetether_api::{
        http::{self, client::LocalClient},
        json::Object,
        marketing::spotless::execute::{Gateways, Outcome, execute},
    };
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        time::Duration,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, "/api/attribution/chain");
        assert_eq!(
            json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap(),
            Value::Object(Object::from([("customer_id".into(), 7_u64.into())]))
        );
        assert!(
            request
                .headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("authorization")
                    && h.value == b"Bearer synthetic-marketing-token")
        );
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
    });
    let client = LocalClient::new(address, Duration::from_secs(5))
        .unwrap()
        .with_bearer("synthetic-marketing-token")
        .unwrap();
    let gateways = Gateways {
        orpc: client.clone(),
        rust: client,
    };
    let args = Object::from([("customer_id".into(), 7_u64.into())]);
    assert_eq!(
        execute(
            &gateways,
            "spotless_get_conversion_attribution",
            &args,
            || true
        )
        .unwrap()
        .initial,
        Outcome::Success(Value::Object(Object::new()))
    );
    server.join().unwrap();
}

#[test]
fn marketing_authorization_binds_account_and_honors_live_policy() {
    use codetether_api::{
        http,
        json::Object,
        marketing::spotless::{access, config},
        policy::{Opa, access::IdentityVerifier, input::RoleConfig},
        protocol::rpc::tasks::AccessError,
    };
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        time::Duration,
    };
    struct Identity(&'static str);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(Object::from([
                ("tenant_id".into(), Value::String(self.0.into())),
                ("user_id".into(), Value::String("subject".into())),
                (
                    "roles".into(),
                    Value::Array(vec![Value::String("admin".into())]),
                ),
            ]))
        }
    }
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = Fixture(std::env::temp_dir().join(format!(
        "spotless-config-{}",
        codetether_api::ids::Uuid::generate().unwrap().hyphenated()
    )));
    std::fs::create_dir(&dir.0).unwrap();
    let token = dir.0.join("token");
    std::fs::write(&token, "synthetic-account-token\n").unwrap();
    let file = dir.0.join("config.json");
    let row = Object::from([
        ("tenant_id".into(), Value::String("t1".into())),
        ("account_id".into(), Value::String("account-one".into())),
        (
            "orpc_address".into(),
            Value::String("127.0.0.1:8081".into()),
        ),
        (
            "rust_address".into(),
            Value::String("127.0.0.1:8080".into()),
        ),
        (
            "orpc_bearer_file".into(),
            Value::String(token.to_str().unwrap().into()),
        ),
        (
            "rust_bearer_file".into(),
            Value::String(token.to_str().unwrap().into()),
        ),
    ]);
    std::fs::write(
        &file,
        json::encode(&Value::Object(Object::from([(
            "bindings".into(),
            Value::Array(vec![Value::Object(row)]),
        )]))),
    )
    .unwrap();
    let config = config::Config::load(&file).unwrap();
    let roles = RoleConfig::default();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for allowed in [true, false] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            let Value::Object(envelope) =
                json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
            else {
                panic!()
            };
            let Value::Object(input) = &envelope["input"] else {
                panic!()
            };
            assert_eq!(input["action"], Value::String("admin:access".into()));
            let Value::Object(resource) = &input["resource"] else {
                panic!()
            };
            assert_eq!(resource["tenant_id"], Value::String("t1".into()));
            assert_eq!(resource["account_id"], Value::String("account-one".into()));
            let body = format!(r#"{{"result":{allowed}}}"#);
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let opa = Opa::new(address).unwrap();
    assert!(matches!(
        access::authorize(
            &config,
            &Identity("t2"),
            &opa,
            &roles,
            "spotless_create_campaign"
        ),
        Err(access::Denied::Forbidden)
    ));
    let bound = access::authorize(
        &config,
        &Identity("t1"),
        &opa,
        &roles,
        "spotless_create_campaign",
    )
    .unwrap();
    assert_eq!(
        (bound.tenant(), bound.user(), bound.binding().account()),
        ("t1", "subject", "account-one")
    );
    assert!(matches!(
        access::authorize(
            &config,
            &Identity("t1"),
            &opa,
            &roles,
            "spotless_create_campaign"
        ),
        Err(access::Denied::Forbidden)
    ));
    server.join().unwrap();
    assert!(matches!(
        access::authorize(
            &config,
            &Identity("t1"),
            &opa,
            &roles,
            "spotless_create_campaign"
        ),
        Err(access::Denied::Unavailable)
    ));
}
