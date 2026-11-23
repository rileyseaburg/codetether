use codetether_api::{
    http::{self, client::LocalClient},
    identity::tenant_realm::{Error, Import, Input},
    json::{self, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn input() -> Input<'static> {
    Input {
        slug: "acme",
        domain: "example.com",
        tenant_id: "tenant-one",
        operation_id: "operation-one",
        admin_id: "admin-one",
        email: "admin@example.com",
        password: "synthetic-password",
        first_name: "A",
        last_name: "User",
        email_verified: true,
        api_secret: "synthetic-secret-at-least-thirty-two-bytes",
        web_redirects: &["https://app.example.com/api/auth/callback/keycloak"],
        web_origins: &["https://app.example.com"],
        mobile_redirects: &[
            "codetether://callback/acme",
            "http://127.0.0.1:49152/callback",
        ],
    }
}
fn obj(v: &Value) -> &codetether_api::json::Object {
    let Value::Object(o) = v else { panic!() };
    o
}
fn array(v: &Value) -> &Vec<Value> {
    let Value::Array(a) = v else { panic!() };
    a
}
fn s(v: &str) -> Value {
    Value::String(v.into())
}
#[test]
fn imports_complete_realm_with_pkce_audience_and_explicit_roles() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
        .unwrap()
        .with_bearer("synthetic-admin-token")
        .unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.target, "/admin/realms");
        assert!(
            req.headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("authorization")
                    && h.value == b"Bearer synthetic-admin-token")
        );
        let value = json::parse(std::str::from_utf8(&req.body).unwrap()).unwrap();
        let realm = obj(&value);
        assert_eq!(realm["realm"], s("acme.example.com"));
        assert_eq!(realm["verifyEmail"], Value::Bool(true));
        assert_eq!(
            obj(&realm["attributes"])["codetether.tenant_id"],
            s("tenant-one")
        );
        assert_eq!(
            obj(&realm["attributes"])["codetether.operation_id"],
            s("operation-one")
        );
        let clients = array(&realm["clients"]);
        assert_eq!(clients.len(), 3);
        for (i, client) in clients.iter().enumerate() {
            let client = obj(client);
            assert_eq!(client["directAccessGrantsEnabled"], Value::Bool(false));
            assert_eq!(client["implicitFlowEnabled"], Value::Bool(false));
            let mapper = obj(&array(&client["protocolMappers"])[0]);
            assert_eq!(mapper["protocolMapper"], s("oidc-audience-mapper"));
            assert_eq!(
                obj(&mapper["config"])["included.client.audience"],
                s("acme-api")
            );
            if i == 1 {
                assert_eq!(client["secret"], s(input().api_secret));
                assert_eq!(client["serviceAccountsEnabled"], Value::Bool(true));
                assert!(array(&client["redirectUris"]).is_empty());
            } else {
                assert!(!client.contains_key("secret"));
                assert_eq!(client["publicClient"], Value::Bool(true));
                assert_eq!(client["standardFlowEnabled"], Value::Bool(true));
                assert_eq!(
                    obj(&client["attributes"])["pkce.code.challenge.method"],
                    s("S256")
                );
            }
        }
        assert_eq!(
            array(&obj(&clients[0])["redirectUris"]),
            &vec![s(input().web_redirects[0])]
        );
        assert!(array(&obj(&clients[2])["webOrigins"]).is_empty());
        let users = array(&realm["users"]);
        assert_eq!(users.len(), 1);
        let user = obj(&users[0]);
        assert_eq!(user["id"], s("admin-one"));
        assert_eq!(user["realmRoles"], Value::Array(vec![s("admin")]));
        assert_eq!(
            obj(&array(&user["credentials"])[0])["value"],
            s("synthetic-password")
        );
        assert_eq!(
            obj(&array(&obj(&realm["roles"])["realm"])[0])["name"],
            s("admin")
        );
        stream
            .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    let plan = Import::new(input()).unwrap();
    assert_eq!(plan.realm(), "acme.example.com");
    let receipt = plan.send(&client, || true).unwrap();
    assert_eq!(receipt.realm, "acme.example.com");
    assert_eq!(receipt.admin_id, "admin-one");
    server.join().unwrap();
}
#[test]
fn failures_never_retry_or_claim_an_existing_realm() {
    for (status, expected) in [
        (409, Error::Conflict),
        (403, Error::Rejected(403)),
        (400, Error::Rejected(400)),
        (500, Error::Unknown),
        (302, Error::Unknown),
        (200, Error::Unknown),
        (0, Error::Unknown),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            if status != 0 {
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
            drop(stream);
            std::thread::sleep(Duration::from_millis(20));
            listener.set_nonblocking(true).unwrap();
            assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        });
        assert_eq!(
            Import::new(input()).unwrap().send(&client, || true),
            Err(expected)
        );
        server.join().unwrap();
    }
}
#[test]
fn rejects_unsafe_redirects_inputs_and_revoked_permission() {
    for redirects in [
        &["https://*.example.com/*"][..],
        &["http://example.com/callback"],
        &["https://example.com/callback#fragment"],
        &["https://user:pass@example.com/callback"],
        &["https://example.com/\n"],
        &[],
    ] {
        assert!(matches!(
            Import::new(Input {
                web_redirects: redirects,
                ..input()
            }),
            Err(Error::Invalid)
        ));
    }
    for slug in ["../master", "a.b", "a/b", "-a", "a-", ""] {
        assert!(matches!(
            Import::new(Input { slug, ..input() }),
            Err(Error::Invalid)
        ));
    }
    assert!(matches!(
        Import::new(Input {
            api_secret: "short",
            ..input()
        }),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        Import::new(Input {
            web_origins: &["https://app.example.com/path"],
            ..input()
        }),
        Err(Error::Invalid)
    ));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
    assert_eq!(
        Import::new(input()).unwrap().send(&client, || false),
        Err(Error::Forbidden)
    );
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}

#[test]
#[ignore = "requires curl plus Docker or CODETETHER_KEYCLOAK_TEST_HOME"]
fn real_keycloak_import_creates_clients_admin_mapping_and_api_audience() {
    use std::process::{Command, Stdio};
    struct Server {
        container: Option<String>,
        process: Option<std::process::Child>,
        directory: Option<std::path::PathBuf>,
    }
    impl Drop for Server {
        fn drop(&mut self) {
            if let Some(process) = &mut self.process {
                let _ = process.kill();
                let _ = process.wait();
            }
            if let Some(directory) = &self.directory {
                let _ = std::fs::remove_dir_all(directory);
            }
            if let Some(container) = &self.container {
                let _ = Command::new("docker")
                    .args(["rm", "-f", container])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
    let mut server = Server {
        container: None,
        process: None,
        directory: None,
    };
    let address = if let Some(home) = std::env::var_os("CODETETHER_KEYCLOAK_TEST_HOME") {
        let directory = std::env::temp_dir().join(format!(
            "ct-keycloak-{}",
            codetether_api::ids::Uuid::generate().unwrap().simple()
        ));
        std::fs::create_dir(&directory).unwrap();
        server.directory = Some(directory.clone());
        assert!(
            Command::new("cp")
                .arg("-a")
                .arg(std::path::Path::new(&home).join("."))
                .arg(&directory)
                .status()
                .unwrap()
                .success()
        );
        // Every test starts with an empty development database.
        let data = directory.join("data");
        if data.exists() {
            std::fs::remove_dir_all(data).unwrap();
        }
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        drop(socket);
        server.process = Some(
            Command::new(directory.join("bin/kc.sh"))
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env(
                    "JAVA_HOME",
                    std::env::var_os("JAVA_HOME").unwrap_or_default(),
                )
                .args([
                    "start-dev",
                    "--http-host=127.0.0.1",
                    &format!("--http-port={}", address.port()),
                ])
                .env("KC_BOOTSTRAP_ADMIN_USERNAME", "fixture-admin")
                .env("KC_BOOTSTRAP_ADMIN_PASSWORD", "fixture-bootstrap-password")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        address.to_string()
    } else {
        let name = format!(
            "ct-keycloak-{}",
            codetether_api::ids::Uuid::generate().unwrap().simple()
        );
        server.container = Some(name.clone());
        let output = Command::new("docker")
            .args([
                "run",
                "--rm",
                "--name",
                &name,
                "-d",
                "-p",
                "127.0.0.1::8080",
                "-e",
                "KC_BOOTSTRAP_ADMIN_USERNAME=fixture-admin",
                "-e",
                "KC_BOOTSTRAP_ADMIN_PASSWORD=fixture-bootstrap-password",
                "quay.io/keycloak/keycloak:26.1.4",
                "start-dev",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = Command::new("docker")
            .args(["port", &name, "8080/tcp"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    assert!(address.starts_with("127.0.0.1:"));
    let base = format!("http://{address}");
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    let token = loop {
        let output=Command::new("curl").args(["--silent","--fail","--max-time","2","--data","client_id=admin-cli&grant_type=password&username=fixture-admin&password=fixture-bootstrap-password",&format!("{base}/realms/master/protocol/openid-connect/token")]).output().unwrap();
        if output.status.success() {
            let v = json::parse(std::str::from_utf8(&output.stdout).unwrap()).unwrap();
            let Value::String(token) = &obj(&v)["access_token"] else {
                panic!()
            };
            break token.clone();
        }
        if let Some(process) = &mut server.process {
            assert!(
                process.try_wait().unwrap().is_none(),
                "Keycloak process exited during startup"
            );
        }
        assert!(
            std::time::Instant::now() < deadline,
            "disposable Keycloak failed to start"
        );
        std::thread::sleep(Duration::from_millis(250));
    };
    let client = LocalClient::new(address.parse().unwrap(), Duration::from_secs(10))
        .unwrap()
        .with_bearer(&token)
        .unwrap();
    // Bootstrap only the disposable fixture with its local admin login. All
    // provisioning below uses a native client-credentials token and scoped roles.
    use codetether_api::identity::keycloak_service_account::{self as service_account, Account};
    let account_body=br#"{"clientId":"native-provisioner","secret":"synthetic-provisioner-client-secret","enabled":true,"protocol":"openid-connect","publicClient":false,"standardFlowEnabled":false,"directAccessGrantsEnabled":false,"serviceAccountsEnabled":true,"fullScopeAllowed":false}"#;
    assert_eq!(
        client
            .post_json("/admin/realms/master/clients", account_body)
            .unwrap()
            .status,
        201
    );
    let admin_get = |path: &str| {
        let r = client.get_json(path).unwrap();
        assert_eq!(r.status, 200);
        json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap()
    };
    let accounts = admin_get("/admin/realms/master/clients?clientId=native-provisioner");
    let Value::String(account_id) = &obj(&array(&accounts)[0])["id"] else {
        panic!()
    };
    let service_user = admin_get(&format!(
        "/admin/realms/master/clients/{account_id}/service-account-user"
    ));
    let Value::String(service_id) = &obj(&service_user)["id"] else {
        panic!()
    };
    let admin_role = admin_get("/admin/realms/master/roles/admin");
    let mapping = json::encode(&Value::Array(vec![admin_role]));
    assert_eq!(
        client
            .post_json(
                &format!("/admin/realms/master/users/{service_id}/role-mappings/realm"),
                mapping.as_bytes()
            )
            .unwrap()
            .status,
        204
    );
    assert_eq!(
        client
            .post_json(
                &format!("/admin/realms/master/clients/{account_id}/scope-mappings/realm"),
                mapping.as_bytes()
            )
            .unwrap()
            .status,
        204
    );
    let gateway = LocalClient::new(address.parse().unwrap(), Duration::from_secs(10)).unwrap();
    let admin_token = service_account::exchange(
        &gateway,
        Account {
            realm: "master",
            client_id: "native-provisioner",
            secret: "synthetic-provisioner-client-secret",
        },
        || true,
    )
    .unwrap();
    let client = admin_token.client(&gateway).unwrap();
    let plan = Import::new(input()).unwrap();
    plan.send(&client, || admin_token.is_valid()).unwrap();
    // The token minted before realm creation cannot contain the new realm's
    // management roles. A recovery call obtains a fresh service credential.
    let admin_token = service_account::exchange(
        &gateway,
        Account {
            realm: "master",
            client_id: "native-provisioner",
            secret: "synthetic-provisioner-client-secret",
        },
        || true,
    )
    .unwrap();
    let client = admin_token.client(&gateway).unwrap();
    let mut inspection_checks = 0;
    let observation = plan.inspect(&client, || {
        inspection_checks += 1;
        true
    });
    assert!(
        observation.is_ok(),
        "inspection failed after {inspection_checks} authorization checks: {observation:?}"
    );
    let observed = observation.unwrap().unwrap();
    assert_eq!(observed.realm, "acme.example.com");
    assert!(observed.password_present);
    assert_eq!(plan.send(&client, || true), Err(Error::Conflict));
    let get = |path: &str| {
        let response = client.get_json(path).unwrap();
        assert_eq!(response.status, 200);
        json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    };
    let realm = get("/admin/realms/acme.example.com");
    assert_eq!(obj(&realm)["realm"], s("acme.example.com"));
    assert_eq!(
        obj(&obj(&realm)["attributes"])["codetether.operation_id"],
        s("operation-one")
    );
    let clients = get("/admin/realms/acme.example.com/clients");
    for id in ["acme-spa", "acme-api", "acme-mobile"] {
        let c = array(&clients)
            .iter()
            .find(|c| obj(c).get("clientId") == Some(&s(id)))
            .unwrap();
        assert_eq!(obj(c)["directAccessGrantsEnabled"], Value::Bool(false));
        if id != "acme-api" {
            assert_eq!(
                obj(&obj(c)["attributes"])["pkce.code.challenge.method"],
                s("S256")
            );
        }
    }
    let user = get("/admin/realms/acme.example.com/users/admin-one");
    assert_eq!(obj(&user)["email"], s("admin@example.com"));
    let roles = get("/admin/realms/acme.example.com/users/admin-one/role-mappings/realm");
    assert!(
        array(&roles)
            .iter()
            .any(|r| obj(r).get("name") == Some(&s("admin")))
    );
    let api_token = service_account::exchange(
        &gateway,
        Account {
            realm: "acme.example.com",
            client_id: "acme-api",
            secret: input().api_secret,
        },
        || true,
    )
    .unwrap();
    let jwt =
        codetether_api::identity::jwt::UnverifiedToken::parse_svid(api_token.bearer().unwrap())
            .unwrap();
    let aud = &jwt.unverified_claims()["aud"];
    assert!(aud == &s("acme-api") || matches!(aud,Value::Array(a) if a.contains(&s("acme-api"))));
    // The observer rejects changed client policy, even in the owned realm.
    let api = array(&clients)
        .iter()
        .find(|c| obj(c).get("clientId") == Some(&s("acme-api")))
        .unwrap();
    let Value::String(id) = &obj(api)["id"] else {
        panic!()
    };
    let api_path = format!("/admin/realms/acme.example.com/clients/{id}");
    let mut changed = obj(api).clone();
    changed.insert("directAccessGrantsEnabled".into(), Value::Bool(true));
    assert_eq!(
        client
            .put_json(&api_path, json::encode(&Value::Object(changed)).as_bytes())
            .unwrap()
            .status,
        204
    );
    assert_eq!(plan.inspect(&client, || true), Err(Error::Conflict));
    assert_eq!(
        client
            .put_json(&api_path, json::encode(api).as_bytes())
            .unwrap()
            .status,
        204
    );
    assert!(plan.inspect(&client, || true).unwrap().is_some());

    // Removing the admitted admin role must not be mistaken for completed setup.
    let role_path = "/admin/realms/acme.example.com/users/admin-one/role-mappings/realm";
    let role = array(&roles)
        .iter()
        .find(|r| obj(r).get("name") == Some(&s("admin")))
        .unwrap();
    let role_body = json::encode(&Value::Array(vec![role.clone()]));
    assert_eq!(
        client
            .delete_json(role_path, role_body.as_bytes())
            .unwrap()
            .status,
        204
    );
    assert_eq!(plan.inspect(&client, || true), Err(Error::Conflict));
    assert_eq!(
        client
            .post_json(role_path, role_body.as_bytes())
            .unwrap()
            .status,
        204
    );
    assert!(plan.inspect(&client, || true).unwrap().is_some());

    // A rotated secret is not a match for the original durable attempt.
    let mut changed = obj(api).clone();
    changed.insert(
        "secret".into(),
        s("different-synthetic-secret-at-least-thirty-two-bytes"),
    );
    assert_eq!(
        client
            .put_json(&api_path, json::encode(&Value::Object(changed)).as_bytes())
            .unwrap()
            .status,
        204
    );
    assert_eq!(plan.inspect(&client, || true), Err(Error::Conflict));
}

#[test]
fn inspection_does_not_recreate_missing_realms_or_follow_unauthorized_reads() {
    for (status, body, revoke, expected) in [
        (404, "", false, Ok(None)),
        (403, "", false, Err(Error::Rejected(403))),
        (200, "not-json", false, Err(Error::Unknown)),
        (
            200,
            r#"{"realm":"another.example.com"}"#,
            false,
            Err(Error::Conflict),
        ),
        (404, "", true, Err(Error::Forbidden)),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(req.method, "GET");
            assert_eq!(req.target, "/admin/realms/acme.example.com");
            assert!(req.body.is_empty());
            write!(
                stream,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            drop(stream);
            std::thread::sleep(Duration::from_millis(20));
            listener.set_nonblocking(true).unwrap();
            assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        });
        let mut checks = 0;
        assert_eq!(
            Import::new(input()).unwrap().inspect(&client, || {
                checks += 1;
                !revoke || checks == 1
            }),
            expected
        );
        server.join().unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    assert_eq!(
        Import::new(input()).unwrap().inspect(&client, || false),
        Err(Error::Forbidden)
    );
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}
