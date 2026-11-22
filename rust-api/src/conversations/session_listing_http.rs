//! HTTP adapter for authorized workspace session listing. The caller must
//! resolve a verified workspace binding before invoking this handler.
use super::{
    access::WorkspaceBinding,
    session_listing::{self, Inputs, Page, Unavailable},
    session_read,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
};

pub fn route(path: &str) -> Option<String> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 6
        || parts[..3] != ["", "v1", "agent"]
        || !matches!(parts[3], "workspaces" | "codebases")
        || parts[5] != "sessions"
    {
        return None;
    }
    super::worker_sync_http::segment(parts[4])
}

#[derive(Debug, PartialEq, Eq)]
struct Query {
    limit: i64,
    offset: i64,
    search: Option<String>,
}
impl Query {
    fn parse(target: &str) -> Option<Self> {
        let mut query = Self {
            limit: 50,
            offset: 0,
            search: None,
        };
        let Some((_, raw)) = target.split_once('?') else {
            return Some(query);
        };
        for pair in raw.split('&').filter(|s| !s.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = decode(key)?;
            let value = decode(value)?;
            match key.as_str() {
                "limit" => query.limit = value.trim().parse::<i64>().ok()?.clamp(1, 200),
                "offset" => query.offset = value.trim().parse::<i64>().ok()?.max(0),
                "q" => query.search = Some(value),
                _ => {}
            }
        }
        Some(query)
    }
}
pub(crate) fn decode(raw: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut input = raw.bytes();
    while let Some(b) = input.next() {
        bytes.push(match b {
            b'+' => b' ',
            b'%' => {
                (char::from(input.next()?).to_digit(16)? * 16
                    + char::from(input.next()?).to_digit(16)?) as u8
            }
            b => b,
        });
    }
    String::from_utf8(bytes).ok()
}

pub fn handle(
    request: &Request,
    workspace: &WorkspaceBinding,
    sources: Inputs<'_>,
    database: impl FnOnce(&WorkspaceBinding, usize) -> Result<Value, Unavailable>,
) -> Response {
    let Some(id) = route(request.path()) else {
        return failure(404, "not_found");
    };
    if id != workspace.id() || !workspace.may_read() {
        return failure(403, "forbidden");
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    let Some(query) = Query::parse(&request.target) else {
        return failure(422, "invalid_query");
    };
    match sources.list(
        workspace,
        Page {
            limit: query.limit,
            offset: query.offset,
            query: query.search.as_deref(),
        },
        database,
    ) {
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
        Err(
            session_listing::Error::Forbidden
            | session_listing::Error::Database(
                session_read::Error::Forbidden
                | session_read::Error::Denied
                | session_read::Error::WrongScope,
            ),
        ) => failure(403, "forbidden"),
        Err(_) => failure(503, "session_listing_unavailable"),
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
    fn routes_decode_identifiers_once_and_reject_other_paths() {
        for kind in ["workspaces", "codebases"] {
            assert_eq!(
                route(&format!("/v1/agent/{kind}/w%20one/sessions")),
                Some("w one".into())
            );
        }
        for path in [
            "/v1/agent/workspaces/../sessions",
            "/v1/agent/workspaces/a%2Fb/sessions",
            "/v1/agent/workspaces/w/sessions/",
            "/v1/agent/workspaces/%FF/sessions",
        ] {
            assert_eq!(route(path), None);
        }
    }
    #[test]
    fn query_defaults_clamps_and_form_decoding() {
        assert_eq!(
            Query::parse("/"),
            Some(Query {
                limit: 50,
                offset: 0,
                search: None
            })
        );
        assert_eq!(
            Query::parse("/?limit=900&offset=-2&q=hello+%26+%E2%9C%93"),
            Some(Query {
                limit: 200,
                offset: 0,
                search: Some("hello & ✓".into())
            })
        );
        assert_eq!(Query::parse("/?limit=4&limit=0").unwrap().limit, 1);
        for raw in ["/?limit=no", "/?offset=1.1", "/?q=%FF", "/?q=%"] {
            assert_eq!(Query::parse(raw), None);
        }
    }
}
