#![cfg(unix)]
use codetether_api::{
    http::{self, client::LocalClient},
    postgres::{
        execution_claim::Error,
        tenant_provisioning_secrets::{self, Profile, Request, Services},
        usage::{Config, Endpoint},
    },
    vault::Store,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn profile() -> Profile<'static> {
    Profile {
        slug: "tenant",
        domain: "example.test",
        tenant_id: "tenant",
        operation_id: "operation",
        admin_id: "admin",
        email: "owner@example.test",
        first_name: "Owner",
        last_name: "Test",
        email_verified: true,
        web_redirects: &["https://app.example.test/callback"],
        web_origins: &["https://app.example.test"],
        mobile_redirects: &["codetether://callback/app"],
    }
}
fn database() -> Config {
    Config {
        endpoint: Endpoint::Unix("/nonexistent-codetether-fixture-database".into()),
        password: None,
        user: "fixture".into(),
        database: "fixture".into(),
        timeout: Duration::from_secs(1),
    }
}
#[test]
fn denied_or_invalid_requests_never_fetch_credentials() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let http = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
    let vault = Store::new(http.clone(), "synthetic-token".into(), "secret".into()).unwrap();
    let password = vault.version("signup/password", 1).unwrap();
    let api = vault.version("signup/api", 1).unwrap();
    let service = vault.version("service/keycloak", 1).unwrap();
    let db = database();
    for mode in 0..3 {
        let mut p = profile();
        if mode == 2 {
            p.slug = "../bad";
        }
        let result = tenant_provisioning_secrets::run(
            Services {
                database: &db,
                vault: &vault,
                keycloak: &http,
                service_realm: "master",
                service_client: "provisioner",
                service_secret: &service,
            },
            Request {
                user: "user",
                display_name: "Workspace",
                plan: codetether_api::tenant_signup::Plan::Free,
                profile: p,
                password: &password,
                api_secret: &api,
            },
            || mode != 0,
            |v| mode != 1 || v != &service,
        );
        assert_eq!(
            result,
            Err(if mode == 2 {
                Error::Invalid
            } else {
                Error::Forbidden
            })
        );
    }
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}
#[test]
fn missing_or_revoked_versions_stop_before_keycloak_or_database() {
    for revoked in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let http =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
        let vault = Store::new(http.clone(), "synthetic-token".into(), "secret".into()).unwrap();
        let password = vault.version("signup/password", 1).unwrap();
        let api = vault.version("signup/api", 1).unwrap();
        let service = vault.version("service/keycloak", 1).unwrap();
        let db = database();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(req.method, "GET");
            assert_eq!(req.target, "/v1/secret/data/signup/password?version=1");
            stream
                .write_all(
                    b"HTTP/1.1 404 Missing\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            drop(stream);
            std::thread::sleep(Duration::from_millis(20));
            listener.set_nonblocking(true).unwrap();
            assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        });
        let mut checks = 0;
        let result = tenant_provisioning_secrets::run(
            Services {
                database: &db,
                vault: &vault,
                keycloak: &http,
                service_realm: "master",
                service_client: "provisioner",
                service_secret: &service,
            },
            Request {
                user: "user",
                display_name: "Workspace",
                plan: codetether_api::tenant_signup::Plan::Free,
                profile: profile(),
                password: &password,
                api_secret: &api,
            },
            || {
                checks += 1;
                !revoked || checks == 1
            },
            |_| true,
        );
        assert_eq!(
            result,
            Err(if revoked {
                Error::Forbidden
            } else {
                Error::Unavailable
            })
        );
        server.join().unwrap();
    }
}

#[test]
fn signup_rejects_verified_email_and_mismatched_subject_before_io() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let http = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
    let vault = Store::new(http.clone(), "synthetic-token".into(), "secret".into()).unwrap();
    let password = vault.version("signup/password", 1).unwrap();
    let api = vault.version("signup/api", 1).unwrap();
    let service = vault.version("service/keycloak", 1).unwrap();
    let db = database();
    for verified in [true, false] {
        let mut p = profile();
        p.email_verified = verified;
        assert_eq!(
            tenant_provisioning_secrets::signup(
                Services {
                    database: &db,
                    vault: &vault,
                    keycloak: &http,
                    service_realm: "master",
                    service_client: "provisioner",
                    service_secret: &service
                },
                Request {
                    user: if verified { "admin" } else { "different" },
                    display_name: "Workspace",
                    plan: codetether_api::tenant_signup::Plan::Free,
                    profile: p,
                    password: &password,
                    api_secret: &api
                },
                || panic!("invalid signup reached authorization"),
                |_| panic!("invalid signup reached secret authorization"),
            ),
            Err(Error::Invalid)
        );
    }
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}
