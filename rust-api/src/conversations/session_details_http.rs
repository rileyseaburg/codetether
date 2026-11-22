//! HTTP session details, invoked only after identity and session ownership
//! resolution have produced a verified binding.
use super::{
    access::SessionBinding,
    session_details::{self, DatabaseUnavailable, Inputs},
    session_read,
    worker_sync_http::segment,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub struct Route {
    pub workspace: String,
    pub session: String,
}
pub fn route(path: &str) -> Option<Route> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 7
        || parts[..3] != ["", "v1", "agent"]
        || !matches!(parts[3], "workspaces" | "codebases")
        || parts[5] != "sessions"
    {
        return None;
    }
    Some(Route {
        workspace: segment(parts[4])?,
        session: segment(parts[6])?,
    })
}
pub fn handle(
    request: &Request,
    session: &SessionBinding<'_>,
    sources: Inputs<'_>,
    database: impl FnOnce(&SessionBinding<'_>) -> Result<Value, DatabaseUnavailable>,
) -> Response {
    let Some(resource) = route(request.path()) else {
        return failure(404, "not_found");
    };
    if resource.workspace != session.workspace().id()
        || resource.session != session.id()
        || !session.may_read()
    {
        return failure(403, "forbidden");
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    match sources.read(session, database) {
        Ok(Some(result)) => {
            let mut response = Response::json(200, &result.response);
            response
                .headers
                .push(("Cache-Control".into(), "no-store".into()));
            if !result.degraded.is_empty() {
                response.headers.push((
                    "X-CodeTether-Source-Errors".into(),
                    result.degraded.len().to_string(),
                ));
            }
            response
        }
        Ok(None) => failure(404, "Session not found"),
        Err(
            session_details::Error::Forbidden
            | session_details::Error::Database(
                session_read::Error::Forbidden
                | session_read::Error::Denied
                | session_read::Error::WrongScope,
            ),
        ) => failure(403, "forbidden"),
        Err(_) => failure(503, "session_details_unavailable"),
    }
}
fn failure(status: u16, detail: &str) -> Response {
    let mut response = Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    );
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn details_routes_are_exact_and_decode_each_segment_once() {
        for alias in ["workspaces", "codebases"] {
            assert_eq!(
                route(&format!("/v1/agent/{alias}/w%20one/sessions/s%252F")),
                Some(Route {
                    workspace: "w one".into(),
                    session: "s%2F".into()
                })
            );
        }
        for path in [
            "/v1/agent/workspaces/w/sessions",
            "/v1/agent/workspaces/w/sessions/s/messages",
            "/v1/agent/workspaces/w/sessions/s/",
            "/v1/agent/workspaces/w/sessions/..",
            "/v1/agent/workspaces/w/sessions/a%2Fb",
            "/v1/agent/workspaces/w/sessions/%FF",
        ] {
            assert_eq!(route(path), None);
        }
    }
}
