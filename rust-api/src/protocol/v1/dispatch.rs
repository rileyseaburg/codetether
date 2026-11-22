//! Unary A2A 1.0 JSON-RPC dispatch. Runtime services own verified identity,
//! authoritative tenant/context lookup, persistence and execution.
use super::{
    GetTaskRequest, Message, Role, SendMessageRequest, Task, WireModel, fields, identifier,
    optional_string, version,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    UnsupportedOperation,
    Unauthorized,
    Forbidden,
    Unavailable,
    InvalidParams,
    NotFound,
    NotCancelable,
    PushUnsupported,
    InvalidResponse,
}
impl Error {
    fn details(self) -> (u16, i64, &'static str) {
        match self {
            Self::UnsupportedOperation => (200, -32004, "Operation not supported"),
            Self::Unauthorized => (401, -32000, "Authentication required"),
            Self::Forbidden => (403, -32000, "Access denied"),
            Self::Unavailable => (503, -32603, "Service unavailable"),
            Self::InvalidParams => (200, -32602, "Invalid parameters"),
            Self::NotFound => (200, -32001, "Task not found"),
            Self::NotCancelable => (200, -32002, "Task cannot be canceled"),
            Self::PushUnsupported => (200, -32003, "Push notifications are not supported"),
            Self::InvalidResponse => (502, -32006, "Invalid agent response"),
        }
    }
}
pub enum Sent {
    Task(Task),
    Message(Message),
}
pub trait Services {
    fn list(
        &mut self,
        request: &super::ListTasksRequest,
    ) -> Result<super::ListTasksResponse, Error>;
    /// Verify credentials and authorize method/tenant before any task operation.
    /// Request tenant is untrusted; bind it to the authenticated identity.
    fn authorize(
        &mut self,
        request: &Request,
        method: &str,
        tenant: Option<&str>,
    ) -> Result<(), Error>;
    /// Preserve or reject supplied context; do not silently create a new one.
    fn send(&mut self, request: &SendMessageRequest) -> Result<Sent, Error>;
    fn get(&mut self, request: &GetTaskRequest) -> Result<Task, Error>;
    fn cancel(&mut self, tenant: Option<&str>, id: &str) -> Result<Task, Error>;
}
pub fn handle(request: &Request, services: &mut impl Services) -> Response {
    if request.method != "POST" {
        let mut response = failure(Value::Null, 405, -32600, "POST required");
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if !matches!(types.as_slice(), [value] if std::str::from_utf8(value).ok().is_some_and(|s| s.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")))
    {
        return failure(Value::Null, 415, -32600, "application/json required");
    }
    let parsed = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok());
    let row = match parsed {
        Some(Value::Object(row)) => row,
        Some(_) => return failure(Value::Null, 200, -32600, "Request payload validation error"),
        None => return failure(Value::Null, 200, -32700, "Invalid JSON payload"),
    };
    let id = match row.get("id") {
        Some(id @ (Value::String(_) | Value::Number(_) | Value::Null)) => id.clone(),
        _ => return failure(Value::Null, 200, -32600, "Request payload validation error"),
    };
    if row.get("jsonrpc") != Some(&Value::String("2.0".into())) {
        return failure(id, 200, -32600, "Request payload validation error");
    }
    let Some(Value::String(method)) = row.get("method") else {
        return failure(id, 200, -32600, "Request payload validation error");
    };
    let headers: Result<Vec<_>, _> = request
        .header_values("a2a-version")
        .map(std::str::from_utf8)
        .collect();
    match headers.ok().map(|values| version::require_current(&values)) {
        Some(Ok(())) => {}
        Some(Err(version::VersionError::Unsupported)) => {
            return failure(id, 200, -32009, "Version not supported");
        }
        _ => return failure(id, 200, -32600, "Invalid version declaration"),
    }
    let params = row
        .get("params")
        .cloned()
        .unwrap_or(Value::Object(Object::new()));
    let result = match method.as_str() {
        "SendMessage" => send(request, &params, services),
        "GetTask" => get(request, &params, services),
        "ListTasks" => match super::ListTasksRequest::from_value(&params) {
            Ok(input) => services
                .authorize(request, "ListTasks", input.tenant.as_deref())
                .and_then(|()| services.list(&input))
                .map(|page| page.to_value()),
            Err(_) => Err(Error::InvalidParams),
        },
        "CancelTask" => cancel(request, &params, services),
        _ => return failure(id, 200, -32601, "Method not found"),
    };
    match result {
        Ok(value) => envelope(id, "result", value, 200),
        Err(error) => {
            let (status, code, message) = error.details();
            failure(id, status, code, message)
        }
    }
}
fn send(request: &Request, params: &Value, services: &mut impl Services) -> Result<Value, Error> {
    let input = SendMessageRequest::from_value(params).map_err(|_| Error::InvalidParams)?;
    if input.message.role != Role::User {
        return Err(Error::InvalidParams);
    }
    services.authorize(request, "SendMessage", input.tenant.as_deref())?;
    let (key, value, context, task_id) = match services.send(&input)? {
        Sent::Task(mut task) => {
            let immediate = input
                .configuration
                .as_ref()
                .is_some_and(|c| c.return_immediately);
            if !immediate && !task.status.state.is_terminal() && !task.status.state.is_interrupted()
            {
                return Err(Error::InvalidResponse);
            }
            limit_history(
                &mut task,
                input.configuration.as_ref().and_then(|c| c.history_length),
            );
            ("task", task.to_value(), task.context_id, Some(task.id))
        }
        Sent::Message(message) => {
            if message.role != Role::Agent {
                return Err(Error::InvalidResponse);
            }
            (
                "message",
                message.to_value(),
                message.context_id,
                message.task_id,
            )
        }
    };
    if context.as_deref().is_none_or(str::is_empty)
        || input
            .message
            .context_id
            .as_ref()
            .is_some_and(|id| Some(id) != context.as_ref())
        || input
            .message
            .task_id
            .as_ref()
            .is_some_and(|id| Some(id) != task_id.as_ref())
    {
        return Err(Error::InvalidResponse);
    }
    Ok(Value::Object(Object::from([(key.into(), value)])))
}
fn get(request: &Request, params: &Value, services: &mut impl Services) -> Result<Value, Error> {
    let input = GetTaskRequest::from_value(params).map_err(|_| Error::InvalidParams)?;
    services.authorize(request, "GetTask", input.tenant.as_deref())?;
    let mut task = services.get(&input)?;
    if task.id != input.id {
        return Err(Error::InvalidResponse);
    }
    limit_history(&mut task, input.history_length);
    Ok(task.to_value())
}
fn cancel(request: &Request, params: &Value, services: &mut impl Services) -> Result<Value, Error> {
    let row = fields(params, "cancel", &["id", "tenant"], &[]).map_err(|_| Error::InvalidParams)?;
    let id = identifier(&row, "id").map_err(|_| Error::InvalidParams)?;
    let tenant = optional_string(&row, "tenant").map_err(|_| Error::InvalidParams)?;
    services.authorize(request, "CancelTask", tenant.as_deref())?;
    let task = services.cancel(tenant.as_deref(), &id)?;
    if task.id != id {
        return Err(Error::InvalidResponse);
    }
    Ok(task.to_value())
}
fn limit_history(task: &mut Task, limit: Option<i32>) {
    if let Some(limit) = limit {
        let remove = task.history.len().saturating_sub(limit as usize);
        task.history.drain(..remove);
    }
}
fn failure(id: Value, status: u16, code: i64, message: &str) -> Response {
    envelope(
        id,
        "error",
        Value::Object(Object::from([
            ("code".into(), Value::from(code)),
            ("message".into(), Value::String(message.into())),
        ])),
        status,
    )
}
fn envelope(id: Value, key: &str, value: Value, status: u16) -> Response {
    let mut response = Response::json(
        status,
        &Value::Object(Object::from([
            ("jsonrpc".into(), Value::String("2.0".into())),
            ("id".into(), id),
            (key.into(), value),
        ])),
    );
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
