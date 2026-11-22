//! Unary A2A 1.0 JSON-RPC dispatch. Runtime services own verified identity,
//! authoritative tenant/context lookup, persistence and execution.
use super::{
    CancelTaskRequest, GetTaskRequest, Message, Role, SendMessageRequest, Task, WireModel,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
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
    pub(super) fn details(self) -> (u16, i64, &'static str) {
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
    fn cancel(&mut self, request: &CancelTaskRequest) -> Result<Task, Error>;
}
pub fn handle(request: &Request, services: &mut impl Services) -> Response {
    match super::rpc_call::Call::parse(request) {
        Ok(call) => handle_call(request, services, call),
        Err(response) => response,
    }
}
pub(super) fn handle_call(
    request: &Request,
    services: &mut impl Services,
    call: super::rpc_call::Call,
) -> Response {
    let super::rpc_call::Call { id, method, params } = call;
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
    validate_context(&input, context.as_deref(), task_id.as_deref())?;
    Ok(Value::Object(Object::from([(key.into(), value)])))
}
pub(super) fn validate_context(
    input: &SendMessageRequest,
    context: Option<&str>,
    task_id: Option<&str>,
) -> Result<(), Error> {
    if context.is_none_or(str::is_empty)
        || input
            .message
            .context_id
            .as_ref()
            .is_some_and(|id| Some(id.as_str()) != context)
        || input
            .message
            .task_id
            .as_ref()
            .is_some_and(|id| Some(id.as_str()) != task_id)
    {
        return Err(Error::InvalidResponse);
    }
    Ok(())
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
    let input = CancelTaskRequest::from_value(params).map_err(|_| Error::InvalidParams)?;
    services.authorize(request, "CancelTask", input.tenant.as_deref())?;
    let task = services.cancel(&input)?;
    if task.id != input.id {
        return Err(Error::InvalidResponse);
    }
    Ok(task.to_value())
}
pub(super) fn limit_history(task: &mut Task, limit: Option<i32>) {
    if let Some(limit) = limit {
        let remove = task.history.len().saturating_sub(limit as usize);
        task.history.drain(..remove);
    }
}
pub(super) fn failure(id: Value, status: u16, code: i64, message: &str) -> Response {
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
