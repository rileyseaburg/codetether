//! Task RPC dispatch. A request-scoped access checker is mandatory.
use super::{Request, Response};
use crate::{
    json::{Object, Value},
    tasks::{Repository, TaskService},
    timestamp::Timestamp,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessError {
    Unauthenticated,
    Forbidden,
    Unavailable,
}
/// Implementations must verify identity, permission, and resource tenancy.
/// This is an integration boundary, not itself an identity verifier.
pub trait TaskAccess {
    fn check(&self, permission: &str, task_id: &str) -> Result<(), AccessError>;
}
/// Dispatch the two migrated task methods. No default allow or fallback exists.
pub fn dispatch<R: Repository>(
    request: &Request,
    access: &impl TaskAccess,
    tasks: &TaskService<R>,
    now: &Timestamp,
) -> Response {
    let permission = match request.method.as_str() {
        "tasks/get" => "tasks:read",
        "tasks/cancel" => "tasks:write",
        _ => return Response::error(&request.id, -32601, "Method not found"),
    };
    let Some(params) = &request.params else {
        return Response::error(&request.id, -32603, "Internal error: Invalid parameters");
    };
    let Some(Value::String(id)) = params.get("id").or_else(|| params.get("task_id")) else {
        return Response::error(&request.id, -32603, "Internal error: Invalid parameters");
    };
    if request.method == "tasks/get"
        && !history_length(
            params
                .get("historyLength")
                .or_else(|| params.get("history_length")),
        )
    {
        return Response::error(&request.id, -32603, "Internal error: Invalid parameters");
    }
    if let Err(error) = access.check(permission, id) {
        let (code, message) = match error {
            AccessError::Unauthenticated => (-32001, "Authentication failed"),
            AccessError::Forbidden => (-32003, "Permission denied"),
            AccessError::Unavailable => (-32603, "Authorization unavailable"),
        };
        return Response::error(&request.id, code, message);
    }
    let result = if request.method == "tasks/get" {
        tasks.get(id)
    } else {
        tasks.cancel(id, now)
    };
    match result {
        Ok(Some(task)) => Response::success(
            &request.id,
            Value::Object(Object::from([("task".into(), task.rpc_value())])),
        ),
        Ok(None) => Response::error(
            &request.id,
            -32603,
            &format!("Internal error: Task not found: {id}"),
        ),
        Err(_) => Response::error(&request.id, -32603, "Internal error"),
    }
}

// Pydantic integer coercion for the optional (currently unused) history limit.
fn history_length(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(_)) => true,
        Some(Value::Number(_)) => super::RequestId::from_value(value.unwrap().clone()).is_ok(),
        Some(Value::String(text)) => {
            let text = text.trim();
            let text = text
                .strip_prefix('+')
                .or_else(|| text.strip_prefix('-'))
                .unwrap_or(text);
            if text.is_empty() {
                return false;
            }
            let bytes = text.as_bytes();
            for (index, byte) in bytes.iter().enumerate() {
                if *byte == b'_'
                    && (index == 0
                        || index + 1 == bytes.len()
                        || !bytes[index - 1].is_ascii_digit()
                        || !bytes[index + 1].is_ascii_digit())
                {
                    return false;
                }
            }
            let clean = text.replace('_', "");
            let (integer, fraction) = clean.split_once('.').unwrap_or((&clean, "0"));
            !integer.is_empty()
                && integer.bytes().all(|b| b.is_ascii_digit())
                && !fraction.is_empty()
                && fraction.bytes().all(|b| b == b'0')
        }
        _ => false,
    }
}
