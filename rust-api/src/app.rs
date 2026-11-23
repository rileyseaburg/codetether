//! Initial runtime wiring. Readiness must remain false until real dependencies
//! and authenticated task dispatch are wired; no placeholder task success exists.
use crate::{
    http::{Request, Response},
    json::{Object, Value},
};

/// Route operational probes for the migration runtime.
pub fn handle(request: Request) -> Response {
    if crate::monitor_ui::recognizes(request.path()) { return crate::monitor_ui::from_env(&request); }
    if request.path() == "/v1/opencode" || request.path().starts_with("/v1/opencode/") {
        return retired_opencode(&request);
    }
    match request.path() {
        "/health/live" | "/health" | "/health/ready" => {
            if !matches!(request.method.as_str(), "GET" | "HEAD") {
                let mut response = json(405, "method_not_allowed");
                response.headers.push(("Allow".into(), "GET, HEAD".into()));
                return response;
            }
            if request.path() == "/health/live" {
                return json(200, "alive");
            }
            let value = Value::Object(Object::from([
                ("status".into(), Value::String("not_ready".into())),
                (
                    "missing".into(),
                    Value::Array(
                        ["identity", "persistence", "dispatch"]
                            .into_iter()
                            .map(|s| Value::String(s.into()))
                            .collect(),
                    ),
                ),
            ]));
            Response::json(503, &value)
        }
        "/" | "/v1/a2a" | "/a2a/jsonrpc" => json(503, "migration_incomplete"),
        _ => json(404, "not_found"),
    }
}
fn json(status: u16, message: &str) -> Response {
    Response::json(
        status,
        &Value::Object(Object::from([(
            "status".into(),
            Value::String(message.into()),
        )])),
    )
}

// RFC 9745 requires a Structured Field Date, not the old boolean header.
fn retired_opencode(request: &Request) -> Response {
    let mut response = Response::json(410, &Value::Object(Object::from([
        ("error".into(), Value::String("deprecated_api_gone".into())),
        ("message".into(), Value::String("The /v1/opencode API has been removed. Use the CodeTether /v1/agent API instead.".into())),
        ("path".into(), Value::String(request.path().into())),
        ("replacement_base".into(), Value::String("/v1/agent".into())),
    ])));
    response.headers.extend([
        ("Deprecation".into(), "@1778025600".into()),
        ("Sunset".into(), "Wed, 06 May 2026 00:00:00 GMT".into()),
        (
            "Link".into(),
            "</v1/agent>; rel=\"successor-version\"".into(),
        ),
        ("Cache-Control".into(), "no-store".into()),
    ]);
    response
}
