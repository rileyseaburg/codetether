//! Old standalone monitor URLs lead to the current authenticated web dashboard.
//! Redirect destinations come only from operator configuration, never requests.
use crate::{
    http::{Request, Response},
    json::{Object, Value},
};
pub fn recognizes(path: &str) -> bool {
    matches!(
        path,
        "/v1/monitor" | "/v1/monitor/" | "/v1/monitor/classic" | "/v1/monitor/monitor.js"
    )
}
pub fn from_env(request: &Request) -> Response {
    handle(
        request,
        std::env::var("CODETETHER_WEB_ORIGIN").ok().as_deref(),
    )
}
fn response(status: u16, code: &str) -> Response {
    let mut response = Response::json(
        status,
        &Value::Object(Object::from([(
            "status".into(),
            Value::String(code.into()),
        )])),
    );
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
pub fn handle(request: &Request, origin: Option<&str>) -> Response {
    if !recognizes(request.path()) {
        return response(404, "not_found");
    }
    if !matches!(request.method.as_str(), "GET" | "HEAD") {
        let mut r = response(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET, HEAD".into()));
        return r;
    }
    if request.path() == "/v1/monitor/monitor.js" {
        return response(410, "standalone_monitor_retired");
    }
    let Some(origin) = origin else {
        return response(503, "web_origin_not_configured");
    };
    let origin = origin.strip_suffix('/').unwrap_or(origin);
    let authority = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"));
    if !authority.is_some_and(crate::object_storage::authority) {
        return response(503, "web_origin_invalid");
    }
    let mut r = response(307, "monitor_moved_to_dashboard");
    r.headers
        .push(("Location".into(), format!("{origin}/dashboard/activity")));
    r
}
