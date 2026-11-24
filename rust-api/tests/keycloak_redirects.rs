use codetether_api::{
    http::{self, client::LocalClient},
    json::{self, Value},
    keycloak_redirects,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
const CURRENT: &str = r#"{"id":"uuid","clientId":"a2a-monitor","enabled":true,"secret":"private-sentinel","attributes":{"pkce.code.challenge.method":"S256"},"redirectUris":["https://existing.example/api/auth/*"],"webOrigins":["https://existing.example"]}"#;
fn exercise(
    apply: bool,
    lookup: &str,
    verification_ok: bool,
) -> Result<json::Object, &'static str> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(3))
        .unwrap()
        .with_bearer("test-token")
        .unwrap();
    let lookup = lookup.to_string();
    let server = std::thread::spawn(move || {
        let mut updated = String::new();
        let calls = if !lookup.contains("a2a-monitor") {
            1
        } else if apply {
            4
        } else {
            2
        };
        for step in 0..calls {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert!(
                request
                    .headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case("authorization")
                        && h.value == b"Bearer test-token")
            );
            let (status, body) = match step {
                0 => {
                    assert_eq!(
                        request.target,
                        "/admin/realms/realm/clients?clientId=a2a-monitor&search=false&max=2"
                    );
                    assert_eq!(request.method, "GET");
                    (200, lookup.clone())
                }
                1 => {
                    assert_eq!(request.target, "/admin/realms/realm/clients/uuid");
                    assert_eq!(request.method, "GET");
                    (200, CURRENT.into())
                }
                2 => {
                    assert_eq!(request.method, "PUT");
                    updated = String::from_utf8(request.body).unwrap();
                    let Value::Object(o) = json::parse(&updated).unwrap() else {
                        panic!()
                    };
                    assert_eq!(o["enabled"], Value::Bool(true));
                    assert_eq!(o["secret"], Value::String("private-sentinel".into()));
                    assert!(o.contains_key("attributes"));
                    assert_eq!(
                        o["webOrigins"],
                        json::parse(
                            r#"["https://existing.example","https://192.168.50.101:3004"]"#
                        )
                        .unwrap()
                    );
                    (204, String::new())
                }
                _ => {
                    assert_eq!(request.method, "GET");
                    (
                        200,
                        if verification_ok {
                            updated.clone()
                        } else {
                            CURRENT.into()
                        },
                    )
                }
            };
            write!(
                stream,
                "HTTP/1.1 {status} Result\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let result = keycloak_redirects::update(
        &client,
        "realm",
        "a2a-monitor",
        &[
            "https://192.168.50.101:3004".into(),
            "https://192.168.50.101:3004".into(),
        ],
        apply,
    );
    server.join().unwrap();
    result
}
#[test]
fn preview_and_apply_preserve_existing_settings_and_hide_secrets() {
    for apply in [false, true] {
        let result = exercise(apply, r#"[{"id":"uuid","clientId":"a2a-monitor"}]"#, true).unwrap();
        assert_eq!(result["applied"], Value::Bool(apply));
        assert!(!json::encode(&Value::Object(result)).contains("private-sentinel"));
    }
}
#[test]
fn incorrect_lookup_and_failed_readback_do_not_report_success() {
    assert!(exercise(true, r#"[{"id":"uuid","clientId":"other"}]"#, true).is_err());
    assert_eq!(
        exercise(true, r#"[{"id":"uuid","clientId":"a2a-monitor"}]"#, false),
        Err("Keycloak update verification failed")
    );
}
#[test]
fn invalid_origins_never_contact_keycloak_and_cli_errors_do_not_echo_tokens() {
    let client =
        LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(1)).unwrap();
    assert_eq!(
        keycloak_redirects::update(&client, "realm", "client", &["https://bad/*".into()], true),
        Err("invalid realm, client or origin")
    );
    let binary = env!("CARGO_BIN_EXE_codetether-keycloak-redirects");
    assert!(
        std::process::Command::new(binary)
            .env_clear()
            .arg("--help")
            .output()
            .unwrap()
            .status
            .success()
    );
    let output = std::process::Command::new(binary)
        .env_clear()
        .args(["--token", "private-sentinel"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-sentinel"));
}

#[test]
fn existing_origin_does_not_write_again() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(3)).unwrap();
    let server = std::thread::spawn(move || {
        for body in [r#"[{"id":"uuid","clientId":"a2a-monitor"}]"#, CURRENT] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(request.method, "GET");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let result = keycloak_redirects::update(
        &client,
        "realm",
        "a2a-monitor",
        &["https://existing.example".into()],
        true,
    )
    .unwrap();
    assert_eq!(result["changed"], Value::Bool(false));
    server.join().unwrap();
}
