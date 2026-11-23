use codetether_api::{
    cloudflare::{self, Config, Error},
    http::{self, client::LocalClient},
    json::{self, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
fn config() -> Config {
    Config::new(
        "zone".into(),
        "account".into(),
        "tunnel".into(),
        "example.com".into(),
        "https://ingress.local:443".into(),
        false,
    )
    .unwrap()
}
fn value(s: &str) -> Value {
    json::parse(s).unwrap()
}
const RECORD: &str = r#"{"id":"record1","type":"CNAME","name":"tenant.example.com","content":"example.com","comment":"Tenant: owner","proxied":true}"#;
const INITIAL: &str = r#"{"ingress":[{"hostname":"other.example.com","service":"http://other"},{"service":"http_status:404"}],"warp-routing":{"enabled":true},"originRequest":{"connectTimeout":30},"other-setting":7}"#;
const ADDED: &str = r#"{"ingress":[{"hostname":"other.example.com","service":"http://other"},{"hostname":"tenant.example.com","service":"https://ingress.local:443","originRequest":{"noTLSVerify":false}},{"service":"http_status:404"}],"warp-routing":{"enabled":true},"originRequest":{"connectTimeout":30},"other-setting":7}"#;
const DNS: &str = "/client/v4/zones/zone/dns_records";
const LIST: &str =
    "/client/v4/zones/zone/dns_records?name=tenant.example.com&type=CNAME&per_page=2";
const TUNNEL: &str = "/client/v4/accounts/account/cfd_tunnel/tunnel/configurations";
struct Step {
    method: &'static str,
    path: &'static str,
    body: Option<Value>,
    response: Option<(u16, String)>,
}
fn step(method: &'static str, path: &'static str, body: Option<Value>, result: &str) -> Step {
    Step {
        method,
        path,
        body,
        response: Some((200, format!(r#"{{"success":true,"result":{result}}}"#))),
    }
}
fn gateway(steps: Vec<Step>) -> (LocalClient, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
        .unwrap()
        .with_bearer("synthetic-token")
        .unwrap();
    let server = thread::spawn(move || {
        for step in steps {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "missing {} {}",
                            step.method,
                            step.path
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(req.method, step.method);
            assert_eq!(req.target, step.path);
            assert!(
                req.headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case("authorization")
                        && h.value == b"Bearer synthetic-token")
            );
            if let Some(body) = step.body {
                assert_eq!(value(std::str::from_utf8(&req.body).unwrap()), body);
            } else {
                assert!(req.body.is_empty());
            }
            if let Some((status, body)) = step.response {
                write!(stream,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        }
        // A queued unexpected request means the implementation made an extra write.
        thread::sleep(Duration::from_millis(30));
        assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    });
    (client, server)
}
fn cfg(s: &str) -> String {
    format!(r#"{{"config":{s}}}"#)
}
#[test]
fn setup_preserves_tunnel_settings_and_reuses_owned_records() {
    let body = value(
        r#"{"type":"CNAME","name":"tenant.example.com","content":"example.com","comment":"Tenant: owner","proxied":true}"#,
    );
    let (client, server) = gateway(vec![
        step("GET", LIST, None, "[]"),
        step("POST", DNS, Some(body), RECORD),
        step("GET", TUNNEL, None, &cfg(INITIAL)),
        step("PUT", TUNNEL, Some(value(&cfg(ADDED))), &cfg(ADDED)),
    ]);
    assert_eq!(
        cloudflare::setup(&config(), &client, "tenant", "owner", || true).unwrap(),
        "record1"
    );
    server.join().unwrap();
    let (client, server) = gateway(vec![
        step("GET", LIST, None, &format!("[{RECORD}]")),
        step("GET", TUNNEL, None, &cfg(ADDED)),
    ]);
    assert_eq!(
        cloudflare::setup(&config(), &client, "tenant", "owner", || true).unwrap(),
        "record1"
    );
    server.join().unwrap();
}
#[test]
fn remove_preserves_other_hosts_and_checks_delete_receipt() {
    let (client, server) = gateway(vec![
        step("GET", LIST, None, &format!("[{RECORD}]")),
        step("GET", TUNNEL, None, &cfg(ADDED)),
        step("PUT", TUNNEL, Some(value(&cfg(INITIAL))), &cfg(INITIAL)),
        step(
            "DELETE",
            "/client/v4/zones/zone/dns_records/record1",
            None,
            r#"{"id":"record1"}"#,
        ),
    ]);
    cloudflare::remove(&config(), &client, "tenant", "owner", || true).unwrap();
    server.join().unwrap();
}
#[test]
fn foreign_records_and_routes_never_get_replaced() {
    let foreign = RECORD.replace("Tenant: owner", "Tenant: other");
    let (client, server) = gateway(vec![step("GET", LIST, None, &format!("[{foreign}]"))]);
    assert_eq!(
        cloudflare::remove(&config(), &client, "tenant", "owner", || true)
            .unwrap_err()
            .cause,
        Error::Conflict
    );
    server.join().unwrap();
    let foreign = ADDED.replace("https://ingress.local:443", "http://elsewhere");
    let (client, server) = gateway(vec![
        step("GET", LIST, None, &format!("[{RECORD}]")),
        step("GET", TUNNEL, None, &cfg(&foreign)),
    ]);
    let failure = cloudflare::setup(&config(), &client, "tenant", "owner", || true).unwrap_err();
    assert_eq!(failure.cause, Error::Conflict);
    assert_eq!(failure.dns_record_id.as_deref(), Some("record1"));
    server.join().unwrap();
}
#[test]
fn uncertain_tunnel_write_retains_receipt_and_stops_before_dns_delete() {
    let mut put = step("PUT", TUNNEL, Some(value(&cfg(INITIAL))), "null");
    put.response = None;
    let (client, server) = gateway(vec![
        step("GET", LIST, None, &format!("[{RECORD}]")),
        step("GET", TUNNEL, None, &cfg(ADDED)),
        put,
    ]);
    let failure = cloudflare::remove(&config(), &client, "tenant", "owner", || true).unwrap_err();
    assert_eq!(failure.cause, Error::Unknown);
    assert_eq!(failure.phase, "tunnel");
    assert_eq!(failure.dns_record_id.as_deref(), Some("record1"));
    server.join().unwrap();
}
#[test]
fn revoked_permission_and_invalid_input_never_write() {
    let (client, server) = gateway(vec![
        step("GET", LIST, None, &format!("[{RECORD}]")),
        step("GET", TUNNEL, None, &cfg(INITIAL)),
    ]);
    let mut calls = 0;
    let failure = cloudflare::setup(&config(), &client, "tenant", "owner", || {
        calls += 1;
        calls < 3
    })
    .unwrap_err();
    assert_eq!(failure.cause, Error::Forbidden);
    server.join().unwrap();
    let (client, server) = gateway(vec![]);
    for invalid in ["../x", "x&name=other", "x.y", "-tenant", "tenant-", ""] {
        assert_eq!(
            cloudflare::setup(&config(), &client, invalid, "owner", || panic!())
                .unwrap_err()
                .cause,
            Error::Invalid
        );
    }
    assert_eq!(
        cloudflare::setup(&config(), &client, "tenant", "owner", || false)
            .unwrap_err()
            .cause,
        Error::Forbidden
    );
    server.join().unwrap();
}

#[test]
fn rejected_and_malformed_receipts_are_not_success_or_retried() {
    for (status, body, cause) in [
        (
            403,
            r#"{"success":false,"errors":[{"message":"denied"}]}"#,
            Error::Rejected(403),
        ),
        (302, "", Error::Rejected(302)),
        (200, r#"{"success":false,"result":[]}"#, Error::Unknown),
        (200, r#"{"success":true,"result":{}}"#, Error::Unknown),
        (200, "not JSON", Error::Unknown),
    ] {
        let mut get = step("GET", LIST, None, "[]");
        get.response = Some((status, body.into()));
        let (client, server) = gateway(vec![get]);
        assert_eq!(
            cloudflare::setup(&config(), &client, "tenant", "owner", || true)
                .unwrap_err()
                .cause,
            cause
        );
        server.join().unwrap();
    }
    let (client, server) = gateway(vec![
        step("GET", LIST, None, &format!("[{RECORD}]")),
        step("GET", TUNNEL, None, &cfg(INITIAL)),
        step("PUT", TUNNEL, Some(value(&cfg(ADDED))), &cfg(INITIAL)),
    ]);
    let result = cloudflare::setup(&config(), &client, "tenant", "owner", || true).unwrap_err();
    assert_eq!(result.cause, Error::Unknown);
    assert_eq!(result.dns_record_id.as_deref(), Some("record1"));
    server.join().unwrap();
}

#[test]
fn malformed_tunnel_configuration_never_gets_overwritten() {
    for bad in [
        r#"{"ingress":[]}"#,
        r#"{"ingress":[{"service":"http_status:404"},{"service":"http_status:404"}]}"#,
        r#"{"ingress":[{"hostname":"other.example.com","service":"http://other"}]}"#,
        r#"{"ingress":[false,{"service":"http_status:404"}]}"#,
        r#"{"ingress":[{"path":"/admin","service":"http_status:404"}]}"#,
    ] {
        let (client, server) = gateway(vec![
            step("GET", LIST, None, &format!("[{RECORD}]")),
            step("GET", TUNNEL, None, &cfg(bad)),
        ]);
        assert!(cloudflare::remove(&config(), &client, "tenant", "owner", || true).is_err());
        server.join().unwrap();
    }
    assert!(
        Config::new(
            "bad/path".into(),
            "account".into(),
            "tunnel".into(),
            "example.com".into(),
            "https://origin".into(),
            false
        )
        .is_err()
    );
    assert!(
        Config::new(
            "zone".into(),
            "account".into(),
            "tunnel".into(),
            "example.com?x".into(),
            "https://origin".into(),
            false
        )
        .is_err()
    );
}

#[test]
fn inspection_reports_complete_and_partial_without_writes() {
    for (dns, tunnel, complete) in [
        (true, true, true),
        (true, false, false),
        (false, true, false),
        (false, false, false),
    ] {
        let records = if dns {
            format!("[{RECORD}]")
        } else {
            "[]".into()
        };
        let (client, server) = gateway(vec![
            step("GET", LIST, None, &records),
            step(
                "GET",
                TUNNEL,
                None,
                &cfg(if tunnel { ADDED } else { INITIAL }),
            ),
            step("GET", LIST, None, &records),
        ]);
        let observed = cloudflare::inspect(&config(), &client, "tenant", "owner", || true).unwrap();
        assert_eq!(observed.complete(), complete);
        assert_eq!(observed.ingress_configured, tunnel);
        assert_eq!(observed.dns_record_id.as_deref(), dns.then_some("record1"));
        assert_eq!(observed.hostname, "tenant.example.com");
        server.join().unwrap();
    }
}
#[test]
fn inspection_rejects_changed_or_foreign_resources_and_revocation() {
    let (client, server) = gateway(vec![
        step("GET", LIST, None, &format!("[{RECORD}]")),
        step("GET", TUNNEL, None, &cfg(ADDED)),
        step("GET", LIST, None, "[]"),
    ]);
    assert_eq!(
        cloudflare::inspect(&config(), &client, "tenant", "owner", || true),
        Err(Error::Conflict)
    );
    server.join().unwrap();
    let (client, server) = gateway(vec![step(
        "GET",
        LIST,
        None,
        &format!("[{}]", RECORD.replace("owner", "other")),
    )]);
    assert_eq!(
        cloudflare::inspect(&config(), &client, "tenant", "owner", || true),
        Err(Error::Conflict)
    );
    server.join().unwrap();
    let (client, server) = gateway(vec![
        step("GET", LIST, None, &format!("[{RECORD}]")),
        step(
            "GET",
            TUNNEL,
            None,
            &cfg(&ADDED.replace("https://ingress.local:443", "https://foreign.local")),
        ),
    ]);
    assert_eq!(
        cloudflare::inspect(&config(), &client, "tenant", "owner", || true),
        Err(Error::Conflict)
    );
    server.join().unwrap();
    let (client, server) = gateway(vec![step("GET", LIST, None, &format!("[{RECORD}]"))]);
    let mut checks = 0;
    assert_eq!(
        cloudflare::inspect(&config(), &client, "tenant", "owner", || {
            checks += 1;
            checks == 1
        }),
        Err(Error::Forbidden)
    );
    server.join().unwrap();
}
