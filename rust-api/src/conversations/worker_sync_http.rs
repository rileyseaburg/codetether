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
