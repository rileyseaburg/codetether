//! HTTP history reads require a session binding from authoritative ownership
//! resolution; neither path IDs nor cache contents establish authorization.
use super::{
    access::SessionBinding,
    history_reader::{DatabaseUnavailable, Inputs, Source},
    session_listing_http, worker_sync_http,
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
    if parts.len() != 8
        || parts[..3] != ["", "v1", "agent"]
        || !matches!(parts[3], "workspaces" | "codebases")
        || parts[5] != "sessions"
        || parts[7] != "messages"
    {
        return None;
    }
    Some(Route {
        workspace: worker_sync_http::segment(parts[4])?,
        session: worker_sync_http::segment(parts[6])?,
    })
}
fn limit(target: &str) -> Option<usize> {
    let mut limit = 100;
    if let Some((_, query)) = target.split_once('?') {
        for pair in query.split('&').filter(|s| !s.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if session_listing_http::decode(key)? == "limit" {
                limit = session_listing_http::decode(value)?.trim().parse().ok()?;
            }
        }
    }
    (limit <= 4096).then_some(limit)
}
pub fn handle(
    request: &Request,
    session: &SessionBinding<'_>,
    sources: Inputs<'_>,
    database: impl FnOnce(&SessionBinding<'_>, usize) -> Result<Vec<Object>, DatabaseUnavailable>,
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
    let Some(limit) = limit(&request.target) else {
        return failure(422, "invalid_limit");
    };
    match sources.read(session, limit, database) {
        Ok(result) => {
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
        Err(sources) if sources.contains(&Source::Authorization) => failure(403, "forbidden"),
        Err(_) => failure(503, "history_unavailable"),
    }
}
fn failure(status: u16, detail: &str) -> Response {
    Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_routes_decode_ids_once() {
        assert_eq!(
            route("/v1/agent/workspaces/w%20one/sessions/s%25/messages"),
            Some(Route {
                workspace: "w one".into(),
                session: "s%".into()
            })
        );
        assert!(route("/v1/agent/codebases/w/sessions/s/messages").is_some());
        for path in [
            "/v1/agent/workspaces/w/sessions/s/messages/sync",
            "/v1/agent/workspaces/w/sessions/s%2Fx/messages",
            "/v1/agent/workspaces/w/sessions/../messages",
            "/v1/agent/workspaces/w/sessions/%FF/messages",
        ] {
            assert_eq!(route(path), None);
        }
    }
    #[test]
    fn history_limit_defaults_and_bounds() {
        assert_eq!(limit("/"), Some(100));
        assert_eq!(limit("/?limit=0"), Some(0));
        assert_eq!(limit("/?limit=1&limit=4096"), Some(4096));
        assert_eq!(limit("/?%6cimit=%32"), Some(2));
        for target in ["/?limit=-1", "/?limit=4097", "/?limit=bad", "/?limit=%FF"] {
            assert_eq!(limit(target), None);
        }
    }
}
