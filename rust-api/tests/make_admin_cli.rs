use codetether_api::{
    http,
    json::{self, Value},
};
use std::{
    fs,
    io::BufReader,
    net::TcpListener,
    process::Command,
    time::{Duration, Instant},
};
#[test]
fn admin_client_uses_exact_match_and_additive_idempotent_request() {
    for mode in ["success", "ambiguous", "missing", "unconfirmed"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "codetether-admin-cli-{}-{mode}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("token");
        fs::write(&path, "synthetic-admin-token\n").unwrap();
        let server = std::thread::spawn(move || {
            let steps = if matches!(mode, "success" | "unconfirmed") {
                2
            } else {
                1
            };
            for step in 0..steps {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline);
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) => panic!("{e}"),
                    }
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
                assert_eq!(
                    request.header_values("authorization").next(),
                    Some(b"Bearer synthetic-admin-token".as_slice())
                );
                let reply = if step == 0 {
                    assert_eq!(request.method, "GET");
                    assert_eq!(
                        request.target,
                        "/v1/admin/rbac/users?realm_name=test&search=person%40example.test&limit=200&offset=0"
                    );
                    match mode {
                        "ambiguous" => {
                            r#"{"realm_name":"test","users":[{"id":"one","email":"person@example.test"},{"id":"two","email":"PERSON@example.test"}]}"#
                        }
                        "missing" => {
                            r#"{"realm_name":"test","users":[{"id":"one","email":"other@example.test"}]}"#
                        }
                        _ => {
                            r#"{"realm_name":"test","users":[{"id":"user/id","email":"PERSON@example.test"}]}"#
                        }
                    }
                } else {
                    assert_eq!(request.method, "PUT");
                    assert_eq!(request.target, "/v1/admin/rbac/users/user%2Fid/roles");
                    assert_eq!(
                        request.header_values("idempotency-key").next(),
                        Some(b"admin-test-key".as_slice())
                    );
                    let Value::Object(body) =
                        json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                    else {
                        panic!()
                    };
                    assert_eq!(body["add_only"], Value::Bool(true));
                    assert_eq!(body["roles"], json::parse(r#"["admin"]"#).unwrap());
                    if mode == "unconfirmed" {
                        r#"{"realm_name":"test","user_id":"wrong","roles":["admin"]}"#
                    } else {
                        r#"{"realm_name":"test","user_id":"user/id","roles":["viewer","admin"]}"#
                    }
                };
                http::write_response(
                    &mut stream,
                    &http::Response::json(200, &json::parse(reply).unwrap()),
                    false,
                )
                .unwrap();
            }
            listener
        });
        let output = Command::new(env!("CARGO_BIN_EXE_codetether-make-admin"))
            .args(["person@example.test", "test", "admin-test-key"])
            .env_clear()
            .env("CODETETHER_API_ADDR", address.to_string())
            .env("CODETETHER_ADMIN_TOKEN_FILE", &path)
            .output()
            .unwrap();
        assert_eq!(
            output.status.success(),
            mode == "success",
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("synthetic-admin-token"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("synthetic-admin-token"));
        let listener = server.join().unwrap();
        assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        fs::remove_dir_all(dir).unwrap();
    }
}
