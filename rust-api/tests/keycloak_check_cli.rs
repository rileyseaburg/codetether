use codetether_api::{
    http,
    json::{self, Value},
};
use std::{
    io::{BufReader, Write},
    net::{SocketAddr, TcpListener},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};
const ISSUER: &str = "https://keycloak.example/realms/test";
fn command(address: SocketAddr) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codetether-keycloak-check"));
    command
        .env_clear()
        .env("KEYCLOAK_GATEWAY_ADDR", address.to_string())
        .env("KEYCLOAK_REALM", "test")
        .env("KEYCLOAK_ISSUER", ISSUER)
        .env("KEYCLOAK_PROVISIONER_CLIENT_ID", "client name")
        .env("KEYCLOAK_PROVISIONER_CLIENT_SECRET", "hidden&secret");
    command
}
fn gateway(responses: Vec<(u16, String)>) -> (SocketAddr, thread::JoinHandle<Vec<http::Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let thread = thread::spawn(move || {
        let mut requests = vec![];
        for (status, body) in responses {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing diagnostic request");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            requests.push(
                http::read_request(&mut BufReader::new(socket.try_clone().unwrap())).unwrap(),
            );
            write!(socket,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        requests
    });
    (address, thread)
}
fn discovery(issuer: &str) -> (u16, String) {
    (
        200,
        format!(r#"{{"issuer":"{issuer}","token_endpoint":"https://attacker.example/token"}}"#),
    )
}
fn no_secrets(output: &Output) {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!text.contains("hidden"));
    assert!(!text.contains("client name"));
}
#[test]
fn discovery_does_not_use_ambient_credentials_or_discovered_endpoints() {
    let (address, server) = gateway(vec![discovery(ISSUER)]);
    let output = command(address).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    no_secrets(&output);
    let requests = server.join().unwrap();
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].target,
        "/realms/test/.well-known/openid-configuration"
    );
    assert!(requests[0].header_values("authorization").next().is_none());
    let Value::Object(report) = json::parse(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(report["service_token_issuer_inspected"], Value::Bool(false));
    assert_eq!(report["signature_verified"], Value::Bool(false));
}
#[test]
fn explicit_service_check_encodes_credentials_and_reports_only_inspection() {
    let Value::Object(fixture) = json::parse(include_str!("fixtures/keycloak-cron.json")).unwrap()
    else {
        panic!()
    };
    let Value::Object(tokens) = &fixture["tokens"] else {
        panic!()
    };
    let Value::String(token) = &tokens["valid"] else {
        panic!()
    };
    let body = format!(r#"{{"token_type":"Bearer","expires_in":300,"access_token":"{token}"}}"#);
    for expected in [ISSUER, "https://other.example/realms/test"] {
        let (address, server) = gateway(vec![discovery(expected), (200, body.clone())]);
        let output = command(address)
            .env("KEYCLOAK_ISSUER", expected)
            .arg("--service-token")
            .output()
            .unwrap();
        assert_eq!(output.status.success(), expected == ISSUER);
        no_secrets(&output);
        assert!(!String::from_utf8_lossy(&output.stdout).contains(token));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(token));
        let requests = server.join().unwrap();
        assert_eq!(
            requests[1].target,
            "/realms/test/protocol/openid-connect/token"
        );
        assert_eq!(requests[1].method, "POST");
        assert_eq!(
            requests[1].body,
            b"grant_type=client_credentials&client_id=client%20name&client_secret=hidden%26secret"
        );
        assert!(requests[1].header_values("authorization").next().is_none());
    }
}
#[test]
fn mismatch_bad_json_and_redirect_stop_before_token_exchange() {
    for response in [
        discovery("https://wrong.example"),
        (200, "not json".into()),
        (302, "hidden provider body".into()),
    ] {
        let (address, server) = gateway(vec![response]);
        let output = command(address).arg("--service-token").output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        no_secrets(&output);
        assert_eq!(server.join().unwrap().len(), 1);
    }
}
#[test]
fn help_and_invalid_configuration_need_no_network() {
    assert!(
        Command::new(env!("CARGO_BIN_EXE_codetether-keycloak-check"))
            .env_clear()
            .arg("--help")
            .output()
            .unwrap()
            .status
            .success()
    );
    let address = "127.0.0.1:1".parse().unwrap();
    for (key, value) in [
        ("KEYCLOAK_GATEWAY_ADDR", "192.0.2.1:80"),
        ("KEYCLOAK_REALM", "../admin"),
        ("KEYCLOAK_ISSUER", "http://insecure.example"),
    ] {
        let output = command(address).env(key, value).output().unwrap();
        assert!(!output.status.success());
        no_secrets(&output);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("transport failed"));
    }
}
