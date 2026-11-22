//! Initial runtime wiring. Readiness must remain false until real dependencies
//! and authenticated task dispatch are wired; no placeholder task success exists.
use crate::{
    http::{Request, Response},
    json::{Object, Value},
};

/// Route operational probes for the migration runtime.
pub fn handle(request: Request) -> Response {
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
