//! HTTP adapter for worker session snapshots. A verified worker assignment
//! permit is required; request fields never establish worker identity.
use super::{
    message_write::CommitError, session_listing_http, session_sync, session_write,
    worker_sync::WorkspacePermit,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};

pub fn route(path: &str) -> Option<String> {
    session_listing_http::route(path.strip_suffix("/sync")?)
}
struct Body {
    worker: String,
    sessions: Vec<Object>,
}
impl Body {
    fn parse(bytes: &[u8]) -> Result<Self, u16> {
        if bytes.len() > 1024 * 1024 {
            return Err(413);
        }
        let Value::Object(mut body) =
            json::parse(std::str::from_utf8(bytes).map_err(|_| 422_u16)?).map_err(|_| 422_u16)?
        else {
            return Err(422);
        };
        let Some(Value::String(worker)) = body.remove("worker_id") else {
            return Err(422);
        };
        if worker.is_empty() || worker.len() > 512 {
            return Err(422);
        }
        let Some(Value::Array(sessions)) = body.remove("sessions") else {
            return Err(422);
        };
        if sessions.len() > 4096 {
            return Err(413);
        }
        let sessions = sessions
            .into_iter()
            .map(|value| match value {
                Value::Object(row) => Ok(row),
                _ => Err(422_u16),
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { worker, sessions })
    }
}
pub fn handle(
    request: &Request,
    permit: &WorkspacePermit<'_>,
    database: &mut impl session_write::Database,
    caches: session_sync::Caches<'_>,
    now: &Timestamp,
) -> Response {
    let Some(workspace) = route(request.path()) else {
        return failure(404, "not_found", 0, false);
    };
    if workspace != permit.workspace_id() {
        return failure(403, "scope_mismatch", 0, false);
    }
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed", 0, false);
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() > 1
        || types.first().is_some_and(|raw| {
            let Ok(text) = std::str::from_utf8(raw) else {
                return true;
            };
            let media = text
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            media != "application/json"
                && !(media.starts_with("application/") && media.ends_with("+json"))
        })
    {
        return failure(415, "unsupported_media_type", 0, false);
    }
    let body = match Body::parse(&request.body) {
        Ok(body) => body,
        Err(status) => return failure(status, "invalid_sync_body", 0, false),
    };
    if body.worker != permit.worker_id() {
        return failure(403, "worker_mismatch", 0, false);
    }
    match session_sync::run(permit, &body.sessions, now, database, caches) {
        Ok(result) => {
            let mut response = Response::json(
                200,
                &Value::Object(Object::from([
                    ("success".into(), Value::Bool(true)),
                    (
                        "sessions_count".into(),
                        Value::from(result.committed as u64),
                    ),
                ])),
            );
            let errors = usize::from(matches!(result.cache, Some(Err(_))))
                + usize::from(matches!(result.memory, Some(Err(_))));
            if errors > 0 {
                response
                    .headers
                    .push(("X-CodeTether-Cache-Errors".into(), errors.to_string()));
            }
            response
        }
        Err(session_sync::Error::Limit) => failure(413, "sync_batch_limit", 0, false),
        Err(session_sync::Error::InvalidSession(error)) => failure(
            if matches!(
                error,
                session_write::Error::Forbidden | session_write::Error::WrongScope
            ) {
                403
            } else {
                422
            },
            "invalid_sync_session",
            0,
            false,
        ),
        Err(session_sync::Error::Persistence { committed, error }) => failure(
            if error == CommitError::Denied {
                403
            } else {
                503
            },
            "sync_persistence_failed",
            committed,
            error == CommitError::OutcomeUnknown,
        ),
    }
}
fn failure(status: u16, error: &str, committed: usize, unknown: bool) -> Response {
    Response::json(
        status,
        &Value::Object(Object::from([
            ("success".into(), Value::Bool(false)),
            ("error".into(), Value::String(error.into())),
            ("committed_sessions".into(), Value::from(committed as u64)),
            ("outcome_unknown".into(), Value::Bool(unknown)),
        ])),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_snapshot_body_shape_and_bounds() {
        assert!(
            Body::parse(br#"{"worker_id":"worker","sessions":[]}"#)
                .unwrap()
                .sessions
                .is_empty()
        );
        for raw in [
            r#"{}"#,
            r#"{"worker_id":"","sessions":[]}"#,
            r#"{"worker_id":"worker","sessions":[null]}"#,
            r#"{"worker_id":"worker","sessions":{}}"#,
            "null",
            "invalid",
        ] {
            assert!(matches!(Body::parse(raw.as_bytes()), Err(422)));
        }
        assert!(matches!(
            Body::parse(&vec![b' '; 1024 * 1024 + 1]),
            Err(413)
        ));
        let oversized = format!(
            r#"{{"worker_id":"worker","sessions":[{}]}}"#,
            vec!["{}"; 4097].join(",")
        );
        assert!(matches!(Body::parse(oversized.as_bytes()), Err(413)));
    }
    #[test]
    fn routes_only_snapshot_sync_and_decodes_workspace_once() {
        assert_eq!(
            route("/v1/agent/workspaces/w%20one/sessions/sync"),
            Some("w one".into())
        );
        assert_eq!(
            route("/v1/agent/codebases/w/sessions/sync"),
            Some("w".into())
        );
        for path in [
            "/v1/agent/workspaces/w/sessions",
            "/v1/agent/workspaces/a%2Fb/sessions/sync",
            "/v1/agent/workspaces/w/sessions/s/sync",
        ] {
            assert_eq!(route(path), None);
        }
    }
}
