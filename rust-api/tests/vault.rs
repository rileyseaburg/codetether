#[path = "support/vault_transit.rs"]
mod vault_transit;
#[path = "support/git_credentials.rs"]
mod git_credentials;
#[path = "support/provider_keys.rs"]
mod provider_keys;
use codetether_api::{
    http::{self, client::LocalClient},
    json::{self, Object, Value},
    vault::{Error, Store},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn secret(value: &str) -> Object {
    Object::from([("password".into(), Value::String(value.into()))])
}
fn client(address: std::net::SocketAddr) -> LocalClient {
    LocalClient::new(address, Duration::from_secs(2)).unwrap()
}
fn store(client: LocalClient) -> Store {
    Store::new(client, "synthetic-vault-token".into(), "secret".into()).unwrap()
}
#[test]
fn writes_are_compare_and_set_and_version_references_are_canonical() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let store = store(client(listener.local_addr().unwrap()));
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.target, "/v1/secret/data/signup/operation");
        assert!(
            req.headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("x-vault-token")
                    && h.value == b"synthetic-vault-token")
        );
        assert_eq!(
            json::parse(std::str::from_utf8(&req.body).unwrap()).unwrap(),
            json::parse(r#"{"data":{"password":"value"},"options":{"cas":0}}"#).unwrap()
        );
        let body = r#"{"data":{"version":1}}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let version = store
        .write("signup/operation", &secret("value"), 0, || true)
        .unwrap();
    assert_eq!(version.number(), 1);
    assert_eq!(
        version.reference(),
        "/v1/secret/data/signup/operation?version=1"
    );
    assert_eq!(store.resolve(&version.reference()).unwrap(), version);
    server.join().unwrap();
    for reference in [
        "/v1/other/data/key?version=1",
        "/v1/secret/data/../key?version=1",
        "/v1/secret/data/key?version=0",
        "/v1/secret/data/key?version=01",
        "/v1/secret/data/key?version=1&extra=1",
    ] {
        assert_eq!(store.resolve(reference), Err(Error::Invalid));
    }
}
#[test]
fn missing_mismatched_or_revoked_reads_never_expose_a_secret() {
    for (status, body, revoke, expected) in [
        (404, "", false, None),
        (
            200,
            r#"{"data":{"data":{"password":"hidden"},"metadata":{"version":2,"destroyed":false,"deletion_time":""}}}"#,
            false,
            Some(Error::Unknown),
        ),
        (
            200,
            r#"{"data":{"data":{"password":"hidden"},"metadata":{"version":1,"destroyed":true,"deletion_time":""}}}"#,
            false,
            None,
        ),
        (
            200,
            r#"{"data":{"data":{"password":"hidden"},"metadata":{"version":1,"destroyed":false,"deletion_time":"deleted"}}}"#,
            false,
            None,
        ),
        (
            200,
            r#"{"data":{"data":{"password":"hidden"},"metadata":{"version":1,"destroyed":false,"deletion_time":""}}}"#,
            true,
            Some(Error::Forbidden),
        ),
        (403, "", false, Some(Error::Rejected(403))),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let store = store(client(listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(req.method, "GET");
            assert_eq!(req.target, "/v1/secret/data/key?version=1");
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
        let result = store.read(&store.version("key", 1).unwrap(), || {
            checks += 1;
            !revoke || checks == 1
        });
        match expected {
            Some(e) => assert!(matches!(result,Err(actual) if actual==e)),
            None => assert!(matches!(result, Ok(None))),
        };
        server.join().unwrap();
    }
}
#[test]
fn uncertain_write_is_not_retried_and_invalid_scope_never_connects() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let store = store(client(listener.local_addr().unwrap()));
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        drop(stream);
        std::thread::sleep(Duration::from_millis(20));
        listener.set_nonblocking(true).unwrap();
        assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    });
    assert_eq!(
        store.write("key", &secret("hidden"), 0, || true),
        Err(Error::Unknown)
    );
    server.join().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let http = client(listener.local_addr().unwrap());
    let other = Store::new(http, "token".into(), "other".into()).unwrap();
    let version = other.version("key", 1).unwrap();
    assert!(matches!(
        store.read(&version, || panic!()),
        Err(Error::Invalid)
    ));
    assert_eq!(store.delete(&version, || panic!()), Err(Error::Invalid));
    assert_eq!(
        other.write("key", &secret("hidden"), 0, || false),
        Err(Error::Forbidden)
    );
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}
#[test]
#[ignore = "requires local Vault binary; starts an isolated in-memory dev server"]
fn real_vault_preserves_versions_rejects_stale_writes_and_deletes_only_selected_version() {
    use std::process::{Command, Stdio};
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let mut server = Server(
        Command::new(
            std::env::var_os("CODETETHER_VAULT_TEST_BINARY").unwrap_or_else(|| "vault".into()),
        )
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args([
            "server",
            "-dev",
            "-dev-no-store-token",
            "-dev-root-token-id=synthetic-vault-token",
            &format!("-dev-listen-address={address}"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap(),
    );
    let http = client(address);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if http
            .get_json("/v1/sys/health")
            .is_ok_and(|r| r.status == 200)
        {
            break;
        }
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "Vault exited during startup"
        );
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    vault_transit::exercise(address);
    let store = store(http);
    git_credentials::exercise(&store);
    provider_keys::exercise(&store);
    provider_keys::exercise_scope(address, &store);
    assert!(store.list("signup", || true).unwrap().is_empty());
    assert_eq!(store.current("signup/test", || true).unwrap(), None);
    assert_eq!(
        store.status(|| true).unwrap()["authenticated"],
        Value::Bool(true)
    );
    let first = store
        .write("signup/test", &secret("first"), 0, || true)
        .unwrap();
    assert_eq!(first.number(), 1);
    let second = store
        .write("signup/test", &secret("second"), 1, || true)
        .unwrap();
    assert_eq!(second.number(), 2);
    assert_eq!(store.list("signup", || true).unwrap(), vec!["test"]);
    assert_eq!(
        store.current("signup/test", || true).unwrap(),
        Some(second.clone())
    );

    assert_eq!(
        store.read(&first, || true).unwrap().unwrap().data(),
        &secret("first")
    );
    assert_eq!(
        store.read(&second, || true).unwrap().unwrap().data(),
        &secret("second")
    );
    assert_eq!(
        store.write("signup/test", &secret("stale"), 1, || true),
        Err(Error::Rejected(400))
    );
    assert!(
        store
            .read(&store.version("signup/test", 3).unwrap(), || true)
            .unwrap()
            .is_none()
    );
    store.delete(&first, || true).unwrap();
    assert!(store.read(&first, || true).unwrap().is_none());
    assert_eq!(
        store.read(&second, || true).unwrap().unwrap().data(),
        &secret("second")
    );
    store.delete(&second, || true).unwrap();
    assert_eq!(
        store.current("signup/test", || true).unwrap(),
        Some(second.clone())
    );
    assert!(store.read(&second, || true).unwrap().is_none());
    let third = store
        .write("signup/test", &secret("third"), second.number(), || true)
        .unwrap();
    assert_eq!(third.number(), 3);
    assert_eq!(store.current("signup/test", || true).unwrap(), Some(third));
    use codetether_api::tenant_signup::{Input, storage};
    let attempt = Input::parse(br#"{"org_name":"Signup Example","admin_email":"owner@example.test","admin_password":"synthetic-password","plan":"enterprise"}"#).unwrap().new_attempt().unwrap();
    let expected = storage::reference(&store, &attempt).unwrap();
    let saved = storage::save(&store, &attempt, || true).unwrap();
    assert_eq!(saved, expected);
    assert!(matches!(
        storage::save(&store, &attempt, || true),
        Err(storage::Error::Vault(Error::Rejected(400)))
    ));
    let recovered = storage::load(&store, &saved, || true).unwrap().unwrap();
    assert_eq!(recovered.operation_id, attempt.operation_id);
    assert_eq!(recovered.user_id, attempt.user_id);
    assert_eq!(recovered.tenant_id, attempt.tenant_id);
    assert_eq!(recovered.input.password(), attempt.input.password());
    assert_eq!(recovered.api_secret(), attempt.api_secret());
    assert_eq!(recovered.input.plan, attempt.input.plan);
    let contents = store.read(&saved, || true).unwrap().unwrap();
    let wrong = store
        .write(
            "signup-attempts/another-operation",
            contents.data(),
            0,
            || true,
        )
        .unwrap();
    assert!(matches!(
        storage::load(&store, &wrong, || true),
        Err(storage::Error::Invalid)
    ));
    let mut checks = 0;
    assert!(matches!(
        storage::load(&store, &saved, || {
            checks += 1;
            checks == 1
        }),
        Err(storage::Error::Vault(Error::Forbidden))
    ));
    store.delete(&saved, || true).unwrap();
    assert!(storage::load(&store, &saved, || true).unwrap().is_none());
}

#[test]
fn diagnostics_verify_tokens_without_returning_secret_metadata() {
    for (status, body, expected) in [
        (
            200,
            r#"{"data":{"id":"synthetic-vault-token","accessor":"private-accessor"}}"#,
            Some(true),
        ),
        (403, r#"{"errors":["private rejection"]}"#, Some(false)),
        (200, r#"{"data":{"id":"another-token"}}"#, None),
        (302, "", None),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let store = store(client(listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            for (path, status, body) in [
                (
                    "/v1/sys/health",
                    200,
                    r#"{"initialized":true,"sealed":false,"cluster_name":"private-cluster"}"#,
                ),
                ("/v1/auth/token/lookup-self", status, body),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
                assert_eq!(req.method, "GET");
                assert_eq!(req.target, path);
                let credential = req
                    .headers
                    .iter()
                    .find(|h| h.name.eq_ignore_ascii_case("x-vault-token"));
                if path.ends_with("lookup-self") {
                    assert_eq!(credential.unwrap().value, b"synthetic-vault-token");
                } else {
                    assert!(credential.is_none());
                }
                write!(stream,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let result = store.status(|| true);
        server.join().unwrap();
        if let Some(authenticated) = expected {
            let status = result.unwrap();
            assert_eq!(status["authenticated"], Value::Bool(authenticated));
            assert_eq!(status["authorization_checked"], Value::Bool(false));
            assert_eq!(status["healthy"], Value::Bool(true));
            let encoded = json::encode(&Value::Object(status));
            for secret in [
                "synthetic-vault-token",
                "private-accessor",
                "private-cluster",
                "private rejection",
            ] {
                assert!(!encoded.contains(secret));
            }
        } else {
            assert_eq!(result, Err(Error::Unknown));
        }
    }
}
#[test]
fn diagnostic_revocation_prevents_token_probe() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let store = store(client(listener.local_addr().unwrap()));
    assert_eq!(store.status(|| false), Err(Error::Forbidden));
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        assert_eq!(req.target, "/v1/sys/health");
        let body = r#"{"initialized":true,"sealed":false}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        drop(stream);
        listener.set_nonblocking(true).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert!(listener.accept().is_err());
    });
    let mut calls = 0;
    assert_eq!(
        store.status(|| {
            calls += 1;
            calls == 1
        }),
        Err(Error::Forbidden)
    );
    server.join().unwrap();
}

#[test]
fn metadata_reads_are_bounded_validated_and_reauthorized() {
    for (listing, status, body, revoke, expected_error) in [
        (
            true,
            200,
            r#"{"data":{"keys":["z","nested/","a","a"]}}"#,
            false,
            None,
        ),
        (
            true,
            200,
            r#"{"data":{"keys":["../escape"]}}"#,
            false,
            Some(Error::Unknown),
        ),
        (
            true,
            200,
            r#"{"data":{"keys":["nested//"]}}"#,
            false,
            Some(Error::Unknown),
        ),
        (
            true,
            200,
            r#"{"data":{"keys":[7]}}"#,
            false,
            Some(Error::Unknown),
        ),
        (
            true,
            200,
            r#"{"data":{"keys":["a"]}}"#,
            true,
            Some(Error::Forbidden),
        ),
        (true, 404, "", false, None),
        (true, 403, "", false, Some(Error::Rejected(403))),
        (true, 302, "", false, Some(Error::Unknown)),
        (false, 200, r#"{"data":{"current_version":2}}"#, false, None),
        (
            false,
            200,
            r#"{"data":{"current_version":0}}"#,
            false,
            Some(Error::Unknown),
        ),
        (
            false,
            200,
            r#"{"data":{"current_version":"2"}}"#,
            false,
            Some(Error::Unknown),
        ),
        (
            false,
            200,
            r#"{"data":{"current_version":9223372036854775808}}"#,
            false,
            Some(Error::Unknown),
        ),
        (
            false,
            200,
            r#"{"data":{"current_version":2}}"#,
            true,
            Some(Error::Forbidden),
        ),
        (false, 404, "", false, None),
        (false, 403, "", false, Some(Error::Rejected(403))),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let store = store(client(listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(req.method, "GET");
            assert_eq!(
                req.target,
                if listing {
                    "/v1/secret/metadata/owner/keys?list=true"
                } else {
                    "/v1/secret/metadata/owner/keys/a"
                }
            );
            assert!(req.body.is_empty());
            assert!(
                req.headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case("x-vault-token")
                        && h.value == b"synthetic-vault-token")
            );
            write!(
                stream,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut calls = 0;
        let permit = || {
            calls += 1;
            !revoke || calls == 1
        };
        let result = if listing {
            store.list("owner/keys", permit).map(|keys| {
                if status == 404 {
                    assert!(keys.is_empty());
                } else {
                    assert_eq!(keys, vec!["a", "z"]);
                }
            })
        } else {
            store.current("owner/keys/a", permit).map(|version| {
                if status == 404 {
                    assert!(version.is_none());
                } else {
                    assert_eq!(version.unwrap().number(), 2);
                }
            })
        };
        assert_eq!(result.err(), expected_error);
        server.join().unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let store = store(client(listener.local_addr().unwrap()));
    for invalid in ["", "../owner", "owner//keys", "/owner", "owner?list=true"] {
        assert_eq!(store.list(invalid, || panic!()), Err(Error::Invalid));
        assert_eq!(store.current(invalid, || panic!()), Err(Error::Invalid));
    }
    assert_eq!(store.list("owner/keys", || false), Err(Error::Forbidden));
    assert_eq!(
        store.current("owner/keys/a", || false),
        Err(Error::Forbidden)
    );
    assert!(listener.accept().is_err());
}

#[test]
fn metadata_listing_rejects_excessive_entries() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let store = store(client(listener.local_addr().unwrap()));
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        let keys = (0..1025)
            .map(|i| Value::String(format!("key-{i}")))
            .collect();
        let body = json::encode(&Value::Object(Object::from([(
            "data".into(),
            Value::Object(Object::from([("keys".into(), Value::Array(keys))])),
        )])));
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    assert_eq!(store.list("owner/keys", || true), Err(Error::Unknown));
    server.join().unwrap();
}
