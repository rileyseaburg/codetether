use codetether_api::{
    http::{Header, Request},
    monitor_ui,
};
fn request(path: &str) -> Request {
    Request {
        method: "GET".into(),
        target: path.into(),
        headers: vec![Header {
            name: "host".into(),
            value: b"untrusted.example".to_vec(),
        }],
        body: vec![],
        trailers: vec![],
    }
}
#[test]
fn old_pages_redirect_only_to_configured_dashboard() {
    for path in [
        "/v1/monitor",
        "/v1/monitor/",
        "/v1/monitor/classic?next=https://evil.example&token=secret",
    ] {
        for origin in [
            "https://app.example",
            "https://192.168.50.101:3004/",
            "http://localhost:3001",
        ] {
            let mut req = request(path);
            for method in ["GET", "HEAD"] {
                req.method = method.into();
                let result = monitor_ui::handle(&req, Some(origin));
                assert_eq!(result.status, 307);
                assert!(result.headers.contains(&(
                    "Location".into(),
                    format!("{}/dashboard/activity", origin.trim_end_matches('/'))
                )));
                assert!(
                    result
                        .headers
                        .contains(&("Cache-Control".into(), "no-store".into()))
                );
                assert!(!String::from_utf8(result.body).unwrap().contains("secret"));
            }
        }
    }
}
#[test]
fn missing_invalid_configuration_and_retired_assets_are_explicit() {
    for origin in [
        None,
        Some("//evil.example"),
        Some("https://app.example/path"),
        Some("https://user:pass@app.example"),
        Some("https://app.example?next=x"),
        Some("https://app.example\r\nX-Test: bad"),
        Some("javascript:alert(1)"),
    ] {
        let result = monitor_ui::handle(&request("/v1/monitor/"), origin);
        assert_eq!(result.status, 503);
        assert!(!result.headers.iter().any(|(name, _)| name == "Location"));
    }
    assert_eq!(
        monitor_ui::handle(&request("/v1/monitor/monitor.js"), None).status,
        410
    );
    assert_eq!(
        monitor_ui::handle(
            &request("/v1/monitor/messages"),
            Some("https://app.example")
        )
        .status,
        404
    );
    let mut req = request("/v1/monitor/");
    req.method = "POST".into();
    assert_eq!(
        monitor_ui::handle(&req, Some("https://app.example")).status,
        405
    );
}

#[test]
fn public_dispatch_recognizes_retired_assets_without_database_access() {
    assert_eq!(
        codetether_api::app::handle(request("/v1/monitor/monitor.js")).status,
        410
    );
    let mut req = request("/v1/monitor/classic");
    req.method = "POST".into();
    assert_eq!(codetether_api::app::handle(req).status, 405);
}
