use super::{Database, registry_test_redis};
use codetether_api::{
    http::{self, client::LocalClient},
    identity::{keycloak_code, keycloak_revocation, keycloak_verify::TrustedIssuer},
    json::{self, Object, Value},
    policy::{Opa, input::RoleConfig},
    postgres::{
        auth_enrollment, execution_claim::Error, keycloak_auth::KeycloakAuthentication,
        loop_http::Services, usage::Config,
    },
    sessions::SessionStore,
    timestamp::Timestamp,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
pub(super) fn exercise(db: &Database, config: &Config, opa: &Opa) {
    let Value::Object(f) =
        json::parse(include_str!("../fixtures/keycloak-enrollment.json")).unwrap()
    else {
        panic!()
    };
    let Value::Object(cases) = &f["cases"] else {
        panic!()
    };
    let issuer = TrustedIssuer::new(
        "https://keycloak.example/realms/test".into(),
        "test".into(),
        ["test-api".into()].into(),
        json::encode(&f["jwks"]),
        4102444800,
    )
    .unwrap();
    let authentication = KeycloakAuthentication::new(issuer, config.clone());
    let mut redis = registry_test_redis::Redis::start(None);
    let mut store = SessionStore::new(redis.client());
    let mut c = db.connect();
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('enroll-tenant','test'); INSERT INTO users(id,email,password_hash,tenant_id,status) VALUES('enrolled-user','enroll@example.test','unused','enroll-tenant','active')").unwrap();
    exercise_http(db, config, opa, &authentication, cases);
    for mode in [
        "success",
        "duplicate",
        "wrong-subject",
        "wrong-nonce",
        "wrong-client",
        "wrong-hash",
        "forged-access",
        "suspended",
        "wrong-tenant",
        "missing",
        "revoked",
    ] {
        let case = cases.get(mode).unwrap_or(&cases["success"]);
        let Value::Object(case) = case else { panic!() };
        let text = |key| match &case[key] {
            Value::String(v) => v.clone(),
            _ => panic!(),
        };
        let access = text("access");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let gateway =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(3)).unwrap();
        let body = json::encode(&Value::Object(Object::from([
            ("access_token".into(), Value::String(access.clone())),
            ("id_token".into(), Value::String(text("id"))),
            (
                "refresh_token".into(),
                Value::String("enrolled-refresh".into()),
            ),
            ("token_type".into(), Value::String("Bearer".into())),
            ("expires_in".into(), Value::from(300u64)),
        ])));
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let req = http::read_request(&mut BufReader::new(&mut socket)).unwrap();
            assert_eq!(req.target, "/realms/test/protocol/openid-connect/token");
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let response = keycloak_code::exchange(
            &gateway,
            keycloak_revocation::Client {
                realm: "test",
                client_id: "browser",
                secret: None,
            },
            keycloak_code::Transaction {
                redirect_uri: "https://app.example/callback",
                expected_challenge: &keycloak_code::challenge(verifier).unwrap(),
            },
            "code",
            verifier,
            || true,
        )
        .unwrap();
        server.join().unwrap();
        match mode {
            "suspended" => {
                c.batch("UPDATE users SET status='suspended' WHERE id='enrolled-user'")
                    .unwrap();
            }
            "wrong-tenant" => {
                c.batch("UPDATE users SET tenant_id='profile-tenant' WHERE id='enrolled-user'")
                    .unwrap();
            }
            "missing" => {
                c.batch("DELETE FROM users WHERE id='enrolled-user'")
                    .unwrap();
            }
            "revoked" => {
                codetether_api::postgres::keycloak_revocations::revoke(config, &access, || true)
                    .unwrap();
            }
            _ => (),
        }
        let result = auth_enrollment::enroll(
            &authentication,
            &response,
            if mode == "wrong-client" {
                "different-client"
            } else {
                "browser"
            },
            "nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn",
            Services {
                database: config,
                opa,
                roles: &RoleConfig::default(),
            },
            &store,
        );
        let now = Timestamp::now_naive_utc().unwrap();
        if mode == "success" {
            let session = result.unwrap();
            redis.restart();
            store = SessionStore::new(redis.client());
            let saved = store.by_token(&access, &now).unwrap().unwrap();
            assert_eq!(saved.id(), session.id());
            assert_eq!(saved.refresh_token(), Some("enrolled-refresh"));
            let Value::Object(public) = saved.public_value() else {
                panic!()
            };
            assert_eq!(public["user_id"], Value::String("enrolled-user".into()));
            assert_eq!(public["tenant_id"], Value::String("enroll-tenant".into()));
            assert!(!public.contains_key("access_token"));
        } else {
            assert!(
                matches!(result, Err(Error::Conflict)) && mode == "duplicate"
                    || matches!(result, Err(Error::Forbidden)) && mode != "duplicate",
                "{mode}"
            );
        }
        assert_eq!(
            store
                .for_owner("enrolled-user", "enroll-tenant", &now)
                .unwrap()
                .len(),
            1,
            "{mode}"
        );
        if mode == "missing" {
            c.batch("INSERT INTO users(id,email,password_hash,tenant_id,status) VALUES('enrolled-user','enroll@example.test','unused','enroll-tenant','active')").unwrap();
        }
        if mode == "suspended" {
            c.batch("UPDATE users SET status='active' WHERE id='enrolled-user'")
                .unwrap();
        }
        if mode == "wrong-tenant" {
            c.batch("UPDATE users SET tenant_id='enroll-tenant' WHERE id='enrolled-user'")
                .unwrap();
        }
    }
    c.batch(
        "DELETE FROM users WHERE id='enrolled-user'; DELETE FROM tenants WHERE id='enroll-tenant'",
    )
    .unwrap();
}

fn exercise_http(
    db: &Database,
    config: &Config,
    opa: &Opa,
    authentication: &KeycloakAuthentication,
    cases: &Object,
) {
    use codetether_api::{
        http::{Header, Request},
        postgres::{auth_logout, auth_oidc},
        sessions::authorization::Store,
    };
    let redis = registry_test_redis::Redis::start(None);
    let states = Store::new(redis.client());
    let sessions = SessionStore::new(redis.client());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let settings = auth_oidc::Config {
        issuer: "https://keycloak.example/realms/test".into(),
        redirect_uri: "https://app.example/v1/auth/oidc/callback".into(),
        provider: auth_logout::Config {
            gateway: LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(3))
                .unwrap(),
            realm: "test".into(),
            client_id: "browser".into(),
            secret: None,
        },
        limit: 10000,
    };
    let request = |target: String| Request {
        method: "GET".into(),
        target,
        headers: vec![],
        trailers: vec![],
        body: vec![],
    };
    let call = |r: &Request| {
        auth_oidc::handle(
            r,
            authentication,
            Services {
                database: config,
                opa,
                roles: &RoleConfig::default(),
            },
            &settings,
            &states,
            &sessions,
        )
    };
    assert_eq!(call(&request(auth_oidc::START.into())).status, 302);
    assert_eq!(
        call(&request(format!(
            "{}?redirect_uri=https://evil.example",
            auth_oidc::START
        )))
        .status,
        422
    );
    let mut foreign = request(auth_oidc::START.into());
    foreign.headers.push(Header {
        name: "origin".into(),
        value: b"https://evil.example".into(),
    });
    assert_eq!(call(&foreign).status, 403);
    // Seed a server-side transaction to match independently signed fixed-nonce
    // fixtures. Entropy generation itself is exercised by authorization_state.
    let state = "s".repeat(43);
    let binding = "b".repeat(43);
    let digest = codetether_api::postgres::keycloak_revocations::digest;
    let raw = json::encode(&Value::Object(Object::from([
        ("issuer".into(), Value::String(settings.issuer.clone())),
        ("realm".into(), Value::String("test".into())),
        ("client_id".into(), Value::String("browser".into())),
        (
            "redirect_uri".into(),
            Value::String(settings.redirect_uri.clone()),
        ),
        ("nonce".into(), Value::String("n".repeat(43))),
        ("verifier".into(), Value::String("v".repeat(43))),
        ("binding_hash".into(), Value::String(digest(&binding))),
    ])));
    redis
        .client()
        .command(&[
            b"SET",
            format!("ct:oidc:state:{}", digest(&state)).as_bytes(),
            raw.as_bytes(),
            b"EX",
            b"600",
        ])
        .unwrap();
    let Value::Object(case) = &cases["success"] else {
        panic!()
    };
    let body = json::encode(&Value::Object(Object::from([
        ("access_token".into(), case["access"].clone()),
        ("id_token".into(), case["id"].clone()),
        ("refresh_token".into(), Value::String("http-refresh".into())),
        ("token_type".into(), Value::String("Bearer".into())),
        ("expires_in".into(), Value::from(300u64)),
    ])));
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let req = http::read_request(&mut BufReader::new(&mut socket)).unwrap();
        let form = String::from_utf8(req.body).unwrap();
        assert!(form.contains(&format!("code_verifier={}", "v".repeat(43))));
        assert!(form.contains("code=server-code"));
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let target = format!(
        "{}?state={state}&iss=https%3A%2F%2Fkeycloak.example%2Frealms%2Ftest&code=server-code",
        auth_oidc::CALLBACK
    );
    let mut callback = request(target.clone());
    assert_eq!(call(&callback).status, 403);
    callback.headers.push(Header {
        name: "cookie".into(),
        value: format!("__Host-codetether-oidc={binding}").into_bytes(),
    });
    callback.target = target.replace("keycloak.example", "evil.example");
    assert_eq!(call(&callback).status, 403);
    callback.target = target;
    let response = call(&callback);
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    server.join().unwrap();
    assert!(
        response
            .headers
            .iter()
            .any(|(k, v)| k == "Set-Cookie" && v.ends_with("Max-Age=0"))
    );
    assert!(
        response
            .headers
            .iter()
            .any(|(k, v)| k == "Cache-Control" && v == "no-store")
    );
    assert!(!response.headers.iter().any(|(k, _)| k == "Location"));
    assert_eq!(
        sessions
            .for_owner(
                "enrolled-user",
                "enroll-tenant",
                &Timestamp::now_naive_utc().unwrap()
            )
            .unwrap()
            .len(),
        1
    );
    assert_eq!(call(&callback).status, 403);
    let mut c = db.connect();
    c.batch("UPDATE signup_admission SET requests=10000, window_started=clock_timestamp()")
        .unwrap();
    assert_eq!(call(&request(auth_oidc::START.into())).status, 429);
    c.batch("DELETE FROM signup_admission").unwrap();
}
