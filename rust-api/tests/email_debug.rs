use codetether_api::{
    http::{Header, Request},
    json::{self, Object, Value},
    policy::{Opa, Rule, access::IdentityVerifier, input::RoleConfig},
    postgres::email_debug::{self, BUILD, Config, EXTRACT, MODEL, PARSE, TEST},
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
struct Identity {
    role: &'static str,
    revoke: bool,
    calls: Cell<u32>,
}
impl IdentityVerifier for Identity {
    fn verify(&self) -> Result<Object, AccessError> {
        let n = self.calls.get();
        self.calls.set(n + 1);
        if self.revoke && n > 0 {
            return Err(AccessError::Unauthenticated);
        }
        Ok(Object::from([
            ("user_id".into(), Value::String("user".into())),
            ("email".into(), Value::String("user@example.test".into())),
            ("email_verified".into(), Value::Bool(true)),
            ("tenant_id".into(), Value::String("tenant".into())),
            (
                "roles".into(),
                Value::Array(vec![Value::String(self.role.into())]),
            ),
            ("auth_source".into(), Value::String("keycloak".into())),
        ]))
    }
}
fn identity(role: &'static str, revoke: bool) -> Identity {
    Identity {
        role,
        revoke,
        calls: Cell::new(0),
    }
}
fn request(method: &str, path: &str, body: &str) -> Request {
    Request {
        method: method.into(),
        target: path.into(),
        headers: vec![Header {
            name: "content-type".into(),
            value: b"application/x-www-form-urlencoded".into(),
        }],
        trailers: vec![],
        body: body.as_bytes().into(),
    }
}
#[test]
fn diagnostics_share_production_parsers_and_require_live_admin_authority() {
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
    let config = Config::new("inbound.example", "task").unwrap();
    let roles = RoleConfig::default();
    exercise_contact(&opa, &roles);
    let call =
        |req: &Request, who: &Identity| email_debug::handle(req, who, &opa, &roles, Some(&config));
    for path in [
        "/v1/email/test/send",
        "/v1/email/test/emails",
        "/v1/email/test/emails/id",
        "/v1/email/inbound/test",
    ] {
        assert!(email_debug::recognizes(path));
        assert_eq!(
            call(
                &request("POST", path, "private body"),
                &identity("admin", false)
            )
            .status,
            410
        );
        assert_eq!(
            call(&request("POST", path, ""), &identity("viewer", false)).status,
            403
        );
    }
    assert!(email_debug::recognizes("/v1/email/preview"));
    assert_eq!(
        call(
            &request("POST", "/v1/email/preview", "{}"),
            &identity("viewer", false)
        )
        .status,
        403
    );
    let build = request(
        "GET",
        &format!("{BUILD}?codebase_id=WorkSpace&session_id=Session"),
        "",
    );
    let response = call(&build, &identity("admin", false));
    assert_eq!(response.status, 200);
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        body["reply_to_address"],
        Value::String("task+Session+WorkSpace@inbound.example".into())
    );
    let single = request("GET", &format!("{BUILD}?session_id=Session"), "");
    assert_eq!(call(&single, &identity("admin", false)).status, 200);
    assert_eq!(
        email_debug::handle(&single, &identity("admin", false), &opa, &roles, None).status,
        503
    );
    let model = request(
        "GET",
        &format!("{MODEL}?subject=Re%3A+hello+%5Bmodel%3Aprovider%2FCaseSensitive%5D"),
        "",
    );
    let response = call(&model, &identity("admin", false));
    assert_eq!(response.status, 200);
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        body["parsed_model"],
        Value::String("provider/CaseSensitive".into())
    );
    assert_eq!(body["cleaned_subject"], Value::String("Re: hello".into()));
    assert_eq!(body["available_aliases"], Value::Array(vec![]));
    for query in [
        "subject=%5Bmodel%3Aone%5D%5Buse%3Atwo%5D",
        "subject=%00",
        "subject=one&subject=two",
        "subject=x&unknown=y",
        "subject=%GG",
    ] {
        assert_eq!(
            call(
                &request("GET", &format!("{MODEL}?{query}"), ""),
                &identity("admin", false)
            )
            .status,
            422
        );
    }
    for query in [
        "session_id=x&session_id=y",
        "session_id=x%2By",
        "session_id=",
        "codebase_id=x",
        "session_id=x&unknown=y",
        "session_id=x&codebase_id=",
    ] {
        assert_eq!(
            call(
                &request("GET", &format!("{BUILD}?{query}"), ""),
                &identity("admin", false)
            )
            .status,
            422
        );
    }
    for req in [&build, &model] {
        for who in [identity("viewer", false), identity("admin", true)] {
            assert_eq!(call(req, &who).status, 403);
        }
        let post = request("POST", &req.target, "");
        assert_eq!(call(&post, &identity("admin", false)).status, 405);
    }
    let raw = request("POST", "/v1/email/test-inbound", "private payload");
    let response = call(&raw, &identity("admin", false));
    assert_eq!(response.status, 410);
    assert!(!String::from_utf8_lossy(&response.body).contains("private payload"));
    let diagnostic = request("POST", TEST, "");
    let response = call(&diagnostic, &identity("admin", false));
    assert_eq!(response.status, 200);
    let Value::Object(status) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(status["delivery_verified"], Value::Bool(false));
    assert_eq!(status["inbound_routing_configured"], Value::Bool(true));
    for who in [identity("viewer", false), identity("admin", true)] {
        assert_eq!(call(&diagnostic, &who).status, 403);
    }
    for bad in [
        request("POST", TEST, "{}"),
        request("POST", &format!("{TEST}?x=1"), ""),
    ] {
        assert_eq!(call(&bad, &identity("admin", false)).status, 422);
    }
    assert_eq!(
        call(&request("GET", TEST, ""), &identity("admin", false)).status,
        405
    );
    let req = request(
        "GET",
        &format!("{PARSE}?to_address=TASK%2BSeSsion%2BWorkspace%40inbound.example"),
        "",
    );
    let response = call(&req, &identity("admin", false));
    assert_eq!(response.status, 200);
    let Value::Object(value) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    let Value::Object(parsed) = &value["parsed"] else {
        panic!()
    };
    assert_eq!(parsed["session_id"], Value::String("SeSsion".into()));
    assert_eq!(parsed["codebase_id"], Value::String("Workspace".into()));
    assert_eq!(parsed["task_id"], Value::Null);
    assert!(
        response
            .headers
            .iter()
            .any(|(k, v)| k == "Cache-Control" && v == "no-store")
    );
    let foreign = request(
        "GET",
        &req.target.replace("inbound.example", "other.example"),
        "",
    );
    let response = call(&foreign, &identity("admin", false));
    assert_eq!(response.status, 200);
    assert!(String::from_utf8_lossy(&response.body).contains("\"session_id\":null"));
    assert_eq!(
        call(
            &request("GET", &format!("{PARSE}?to_address=x&to_address=y"), ""),
            &identity("admin", false)
        )
        .status,
        422
    );
    assert_eq!(
        email_debug::handle(&req, &identity("admin", false), &opa, &roles, None).status,
        503
    );
    for who in [identity("viewer", false), identity("admin", true)] {
        assert_eq!(call(&req, &who).status, 403);
    }
    let extract = request("POST", EXTRACT, "body=H%C3%A9llo%0A%0A%3E+old");
    let response = call(&extract, &identity("admin", false));
    assert_eq!(response.status, 200);
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(body["extracted"], Value::String("Héllo".into()));
    assert_eq!(body["extracted_length"], Value::from(5u64));
    assert_eq!(
        body["original_length"],
        Value::from("Héllo\n\n> old".chars().count() as u64)
    );
    let mut multipart = request(
        "POST",
        EXTRACT,
        "--test\r\nContent-Disposition: form-data; name=\"body\"\r\n\r\nReply\r\n> prior\r\n--test--\r\n",
    );
    multipart.headers[0].value = b"multipart/form-data; boundary=test".into();
    assert_eq!(call(&multipart, &identity("admin", false)).status, 200);
    for body in ["body=one&body=two", "other=value", "body=%Q0", "body=%00"] {
        assert_eq!(
            call(&request("POST", EXTRACT, body), &identity("admin", false)).status,
            422,
            "{body}"
        );
    }
    assert_eq!(
        call(&request("GET", EXTRACT, ""), &identity("admin", false)).status,
        405
    );
    assert_eq!(
        call(
            &request("POST", EXTRACT, &"x".repeat(1_048_577)),
            &identity("admin", false)
        )
        .status,
        413
    );
}

fn exercise_contact(opa: &Opa, roles: &RoleConfig) {
    use codetether_api::{
        http::{client::LocalClient, read_request},
        postgres::email_contact::{self, Config, PATH},
    };
    use std::io::{BufReader, Write};
    for (provider, expected) in [
        (Some(202), 202),
        (Some(200), 202),
        (Some(302), 502),
        (Some(500), 502),
        (None, 503),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
            .unwrap()
            .with_bearer("synthetic-contact-key")
            .unwrap();
        let config = Config::new(
            "tenant",
            "inbound.example",
            "operator@example.test",
            "sender@example.test",
            client.clone(),
        )
        .unwrap();
        let mut req = request(
            "POST",
            PATH,
            r#"{"from":"user@example.test","to":"support@inbound.example","subject":"Help","text":"Question <script> not HTML"}"#,
        );
        req.headers[0].value = b"application/json".to_vec();
        for who in [identity("viewer", false), identity("admin", true)] {
            assert_eq!(
                email_contact::handle(&req, &who, opa, roles, &config).status,
                403
            );
        }
        let foreign = Config::new(
            "other-tenant",
            "inbound.example",
            "operator@example.test",
            "sender@example.test",
            client,
        )
        .unwrap();
        assert_eq!(
            email_contact::handle(&req, &identity("admin", false), opa, roles, &foreign).status,
            403
        );
        for (old, new, status) in [
            ("user@example.test", "forged@example.test", 403),
            ("support@inbound.example", "support@foreign.example", 422),
            ("support@inbound.example", "random@inbound.example", 422),
        ] {
            let mut invalid = request(
                "POST",
                PATH,
                &String::from_utf8(req.body.clone())
                    .unwrap()
                    .replace(old, new),
            );
            invalid.headers[0].value = b"application/json".to_vec();
            assert_eq!(
                email_contact::handle(&invalid, &identity("admin", false), opa, roles, &config)
                    .status,
                status
            );
        }
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let sent = read_request(&mut BufReader::new(stream.try_clone().unwrap())).unwrap();
            assert_eq!(sent.target, "/v3/mail/send");
            assert_eq!(
                sent.header_values("authorization").next(),
                Some(b"Bearer synthetic-contact-key".as_slice())
            );
            let Value::Object(payload) =
                json::parse(std::str::from_utf8(&sent.body).unwrap()).unwrap()
            else {
                panic!()
            };
            assert_eq!(
                payload["reply_to"],
                Value::Object(Object::from([(
                    "email".into(),
                    Value::String("user@example.test".into())
                )]))
            );
            let encoded = json::encode(&Value::Object(payload));
            assert!(encoded.contains("operator@example.test"));
            assert!(encoded.contains("text/plain"));
            assert!(!encoded.contains("text/html"));
            if let Some(status) = provider {
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
        });
        let result = email_contact::handle(&req, &identity("admin", false), opa, roles, &config);
        assert_eq!(result.status, expected);
        assert!(!String::from_utf8_lossy(&result.body).contains("operator@example.test"));
        server.join().unwrap();
    }
}
