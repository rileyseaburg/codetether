//! JSON contract for the worker message-sync route. Routing and authentication
//! must produce the matching session permit before invoking the sync operation.
use super::{
    message_write::CommitError,
    worker_sync::{self, SyncError, SyncedWithUsage},
};
use crate::{
    http::Response,
    json::{self, Object, Value},
};
pub struct Body {
    pub worker_id: String,
    pub messages: Vec<Value>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Route {
    pub workspace: String,
    pub session: String,
}
pub fn route(path: &str) -> Option<Route> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 9
        || parts[..3] != ["", "v1", "agent"]
        || !matches!(parts[3], "workspaces" | "codebases")
        || parts[5] != "sessions"
        || parts[7..] != ["messages", "sync"]
    {
        return None;
    }
    Some(Route {
        workspace: segment(parts[4])?,
        session: segment(parts[6])?,
    })
}
pub(crate) fn segment(raw: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut input = raw.as_bytes().iter().copied();
    while let Some(b) = input.next() {
        bytes.push(if b == b'%' {
            let hi = char::from(input.next()?).to_digit(16)?;
            let lo = char::from(input.next()?).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            b
        });
    }
    let value = String::from_utf8(bytes).ok()?;
    if value.is_empty()
        || matches!(value.as_str(), "." | "..")
        || value
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
    {
        return None;
    }
    Some(value)
}
/// Invoke only after authenticating and creating a permit for the routed
/// resource. This guard checks the resource and worker again before any I/O.
pub fn handle(
    request: &crate::http::Request,
    permit: &worker_sync::Permit<'_, '_>,
    database: &mut impl super::message_write::Database,
    caches: worker_sync::Caches<'_>,
    now: &crate::timestamp::Timestamp,
    record: impl FnMut(
        &crate::billing::usage::Request,
    ) -> Result<crate::billing::usage::Recorded, crate::billing::usage::Error>,
) -> Response {
    let Some(resource) = route(request.path()) else {
        return failure(404, "not_found", 0, false);
    };
    if resource.workspace != permit.workspace_id() || resource.session != permit.session_id() {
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
        Err(error) => return invalid(error),
    };
    if !body.matches(permit) {
        return failure(403, "worker_mismatch", 0, false);
    }
    let result = permit.synchronize_with_usage(&body.messages, now, database, caches, record);
    match result {
        Ok(result) => response(Ok(&result)),
        Err(error) => response(Err(error)),
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidBody {
    Json,
    Fields,
    Limit,
}
impl Body {
    pub fn parse(bytes: &[u8]) -> Result<Self, InvalidBody> {
        if bytes.len() > 1024 * 1024 {
            return Err(InvalidBody::Limit);
        }
        let Value::Object(mut object) =
            json::parse(std::str::from_utf8(bytes).map_err(|_| InvalidBody::Json)?)
                .map_err(|_| InvalidBody::Json)?
        else {
            return Err(InvalidBody::Fields);
        };
        let Some(Value::String(worker_id)) = object.remove("worker_id") else {
            return Err(InvalidBody::Fields);
        };
        if worker_id.is_empty() || worker_id.len() > 512 {
            return Err(InvalidBody::Fields);
        }
        let Some(Value::Array(messages)) = object.remove("messages") else {
            return Err(InvalidBody::Fields);
        };
        if messages.len() > 4096 {
            return Err(InvalidBody::Limit);
        }
        if messages.iter().any(|v| !matches!(v, Value::Object(_))) {
            return Err(InvalidBody::Fields);
        }
        Ok(Self {
            worker_id,
            messages,
        })
    }
    /// Must pass before using an existing permit; the payload cannot select a
    /// different worker from the one whose credentials were verified.
    pub fn matches(&self, permit: &worker_sync::Permit<'_, '_>) -> bool {
        self.worker_id == permit.worker_id()
    }
}
pub fn invalid(error: InvalidBody) -> Response {
    failure(
        if error == InvalidBody::Limit {
            413
        } else {
            422
        },
        "invalid_sync_body",
        0,
        false,
    )
}
pub fn response(result: Result<&SyncedWithUsage, SyncError>) -> Response {
    match result {
        Ok(result) => {
            let mut response = Response::json(
                200,
                &Value::Object(Object::from([
                    ("success".into(), Value::Bool(true)),
                    (
                        "messages_count".into(),
                        Value::from(result.sync.committed as u64),
                    ),
                ])),
            );
            let cache_errors = usize::from(matches!(result.sync.caches.memory, Some(Err(_))))
                + usize::from(matches!(result.sync.caches.redis, Some(Err(_))));
            let usage_errors = result
                .usage
                .iter()
                .filter(|v| matches!(v, Some(Err(_))))
                .count();
            if cache_errors > 0 {
                response
                    .headers
                    .push(("X-CodeTether-Cache-Errors".into(), cache_errors.to_string()));
            }
            if usage_errors > 0 {
                response
                    .headers
                    .push(("X-CodeTether-Usage-Errors".into(), usage_errors.to_string()));
            }
            response
        }
        Err(SyncError::Preparation(worker_sync::Error::BatchLimit)) => {
            failure(413, "sync_batch_limit", 0, false)
        }
        Err(SyncError::Preparation(worker_sync::Error::Unauthenticated)) => {
            failure(401, "unauthenticated", 0, false)
        }
        Err(SyncError::Preparation(worker_sync::Error::Forbidden)) => {
            failure(403, "forbidden", 0, false)
        }
        Err(SyncError::Preparation(worker_sync::Error::Unavailable)) => {
            failure(503, "unavailable", 0, false)
        }
        Err(SyncError::Preparation(_)) => failure(422, "invalid_sync_messages", 0, false),
        Err(SyncError::Persistence(failure_info)) => {
            let status = if failure_info.error == CommitError::Denied {
                403
            } else {
                503
            };
            failure(
                status,
                "sync_persistence_failed",
                failure_info.committed,
                failure_info.error == CommitError::OutcomeUnknown,
            )
        }
    }
}
fn failure(status: u16, code: &str, committed: usize, unknown: bool) -> Response {
    Response::json(
        status,
        &Value::Object(Object::from([
            ("success".into(), Value::Bool(false)),
            ("error".into(), Value::String(code.into())),
            ("committed_messages".into(), Value::from(committed as u64)),
            ("outcome_unknown".into(), Value::Bool(unknown)),
        ])),
    )
}
