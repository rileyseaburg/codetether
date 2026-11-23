#![cfg(unix)]
#[path = "support/redis.rs"]
mod support;
use codetether_api::{
    http::{Header, Request},
    sessions::{
        authorization::{Config, Store},
        authorization_browser::{self as browser},
    },
};
fn config() -> Config<'static> {
    Config {
        issuer: "https://auth.example/realms/test",
        realm: "test",
        client_id: "browser&client",
        redirect_uri: "https://app.example/callback",
    }
}
fn begin(store: &Store) -> (String, String) {
    let response = browser::begin(store, config()).unwrap();
    assert_eq!(response.status, 302);
    let header = |name| {
        response
            .headers
            .iter()
            .find(|(key, _)| key == name)
            .unwrap()
            .1
            .clone()
    };
    let location = header("Location");
    let cookie = header("Set-Cookie");
    assert!(location.starts_with("https://auth.example/realms/test/protocol/openid-connect/auth?"));
    assert!(location.contains("client_id=browser%26client"));
    assert!(location.contains("response_type=code&response_mode=query"));
    assert!(location.contains("code_challenge_method=S256"));
    assert_eq!(header("Cache-Control"), "no-store");
    assert_eq!(header("Referrer-Policy"), "no-referrer");
    assert!(cookie.ends_with("; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=600"));
    assert!(!cookie.contains("Domain="));
    let cookie = cookie.split(';').next().unwrap().to_string();
    assert!(!location.contains(cookie.split_once('=').unwrap().1));
    let state = location
        .split('&')
        .find_map(|p| p.strip_prefix("state="))
        .unwrap()
        .to_string();
    (state, cookie)
}
fn request(state: &str, cookie: &str) -> Request {
    Request {
        method: "GET".into(),
        target: format!(
            "/callback?state={state}&iss=https%3A%2F%2Fauth.example%2Frealms%2Ftest&code=code%2Bvalue"
        ),
        headers: vec![Header {
            name: "cookie".into(),
            value: cookie.as_bytes().into(),
        }],
        trailers: vec![],
        body: vec![],
    }
}
#[test]
fn browser_round_trip_binds_cookie_issuer_and_single_use_state() {
    let mut redis = support::Redis::start(None);
    let store = Store::new(redis.client());
    let (state, cookie) = begin(&store);
    redis.restart();
    let store = Store::new(redis.client());
    let req = request(&state, &cookie);
    let callback = browser::consume(&store, config(), &req).unwrap();
    assert_eq!(callback.code, "code+value");
    assert_eq!(callback.saved.client_id, "browser&client");
    assert!(browser::consume(&store, config(), &req).is_err());
    let mut response = codetether_api::http::Response {
        status: 400,
        headers: vec![],
        body: vec![],
    };
    browser::clear_cookie(&mut response);
    assert!(
        response
            .headers
            .iter()
            .any(|(k, v)| k == "Set-Cookie" && v.ends_with("Max-Age=0"))
    );
}
#[test]
fn rejects_ambiguous_unbound_and_foreign_callbacks_without_consuming_good_state() {
    let redis = support::Redis::start(None);
    let store = Store::new(redis.client());
    let (state, cookie) = begin(&store);
    let (_, wrong_cookie) = begin(&store);
    for variant in 0..8 {
        let mut req = request(&state, &cookie);
        match variant {
            0 => req.target.push_str("&%73tate=duplicate"),
            1 => req.target = req.target.replace("auth.example", "evil.example"),
            2 => req.headers.clear(),
            3 => req.headers[0].value = wrong_cookie.as_bytes().into(),
            4 => req.headers.push(Header {
                name: "Cookie".into(),
                value: cookie.as_bytes().into(),
            }),
            5 => req.target.push_str("&x=%Q0"),
            6 => req.method = "POST".into(),
            _ => req.target = req.target.replace("/callback?", "/other?"),
        }
        assert!(
            browser::consume(&store, config(), &req).is_err(),
            "variant {variant}"
        );
    }
    assert!(browser::consume(&store, config(), &request(&state, &cookie)).is_ok());
}
#[test]
fn provider_error_consumes_state_and_configuration_cannot_inject_parameters() {
    let redis = support::Redis::start(None);
    let store = Store::new(redis.client());
    let (state, cookie) = begin(&store);
    let mut req = request(&state, &cookie);
    req.target.push_str("&error=access_denied");
    assert!(browser::consume(&store, config(), &req).is_err());
    assert!(browser::consume(&store, config(), &request(&state, &cookie)).is_err());
    assert!(
        browser::begin(
            &store,
            Config {
                issuer: "https://auth.example/?inject=1/realms/test",
                ..config()
            }
        )
        .is_err()
    );
    assert!(
        browser::begin(
            &store,
            Config {
                redirect_uri: "https://app.example/callback?state=fixed",
                ..config()
            }
        )
        .is_err()
    );
}
