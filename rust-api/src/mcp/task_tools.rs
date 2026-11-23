//! Agent-execution MCP tools. Compose behind Endpoint's MCP permission check with
//! a TaskAccess bound to the SAME verified caller and authoritative resource data.
use super::{Request, dispatch::HandlerError};
mod listing;
mod updates;
use crate::{
    execution::repository::{self, Repository},
    json::{self, Object, Value},
    protocol::rpc::tasks::{AccessError, TaskAccess},
    timestamp::Timestamp,
};

pub struct TaskTools<'a, R: Repository, A: TaskAccess> {
    pub tasks: &'a R,
    pub access: &'a A,
    pub now: &'a Timestamp,
}
impl<R: Repository, A: TaskAccess> TaskTools<'_, R, A> {
    pub fn invoke(&self, request: &Request) -> Result<Object, HandlerError> {
        if request.method == "tools/list" {
            if request.params.keys().any(|k| k != "_meta") {
                return Err(HandlerError::InvalidParams);
            }
            return Ok(Object::from([
                ("resultType".into(), Value::String("complete".into())),
                ("tools".into(), Value::Array(definitions())),
            ]));
        }
        if request.method != "tools/call" {
            return Err(HandlerError::Unsupported);
        }
        if request
            .params
            .keys()
            .any(|k| !["_meta", "name", "arguments"].contains(&k.as_str()))
        {
            return Err(HandlerError::InvalidParams);
        }
        let Some(Value::String(name)) = request.params.get("name") else {
            return Err(HandlerError::InvalidParams);
        };
        if matches!(name.as_str(), "list_tasks" | "get_task_updates") {
            let arguments = match request.params.get("arguments") {
                Some(Value::Object(arguments)) => arguments.clone(),
                None => Object::new(),
                _ => return Err(HandlerError::InvalidParams),
            };
            return if name == "get_task_updates" {
                updates::list(self, &arguments)
            } else {
                listing::list(self, &arguments)
            };
        }
        let permission = match name.as_str() {
            "get_task" => "tasks:read",
            "cancel_task" => "tasks:write",
            _ => return Err(HandlerError::InvalidParams),
        };
        let Some(Value::Object(arguments)) = request.params.get("arguments") else {
            return Err(HandlerError::InvalidParams);
        };
        let Some(Value::String(id)) = arguments.get("task_id") else {
            return Err(HandlerError::InvalidParams);
        };
        if arguments.len() != 1 || id.is_empty() || id.chars().count() > 1024 {
            return Err(HandlerError::InvalidParams);
        }
        self.access.check(permission, id).map_err(|e| match e {
            AccessError::Unauthenticated => HandlerError::Unauthorized,
            AccessError::Forbidden => HandlerError::Forbidden,
            AccessError::Unavailable => HandlerError::Unavailable,
        })?;
        let result = if name == "get_task" {
            self.tasks.get(id)
        } else {
            self.tasks.cancel_pending(id, self.now)
        };
        match result {
            Ok(Some(task))
                if task.id() != id
                    || (name == "cancel_task"
                        && task.status() != crate::execution::Status::Cancelled) =>
            {
                Err(HandlerError::Unavailable)
            }
            Ok(Some(task)) => Ok(output(
                false,
                Object::from([("task".into(), task.to_value())]),
            )),
            Ok(None) => Ok(output(
                true,
                Object::from([("error".into(), Value::String("Task not found".into()))]),
            )),
            Err(repository::Error::NotCancelable) => Ok(output(
                true,
                Object::from([(
                    "error".into(),
                    Value::String("Task cannot be cancelled in its current state".into()),
                )]),
            )),
            Err(_) => Err(HandlerError::Unavailable),
        }
    }
}
fn output(error: bool, body: Object) -> Object {
    let body = Value::Object(body);
    Object::from([
        ("resultType".into(), Value::String("complete".into())),
        ("isError".into(), Value::Bool(error)),
        (
            "content".into(),
            Value::Array(vec![Value::Object(Object::from([
                ("type".into(), Value::String("text".into())),
                ("text".into(), Value::String(json::encode(&body))),
            ]))]),
        ),
        ("structuredContent".into(), body),
    ])
}
fn definition(name: &str, description: &str) -> Value {
    Value::Object(Object::from([
        ("name".into(), Value::String(name.into())),
        ("description".into(), Value::String(description.into())),
        ("inputSchema".into(), json::parse(r#"{"type":"object","properties":{"task_id":{"type":"string","minLength":1,"maxLength":1024}},"required":["task_id"],"additionalProperties":false}"#).expect("static schema")),
    ]))
}

/// The same task definitions are used by listing and progressive discovery.
pub fn definitions() -> Vec<Value> {
    vec![
        definition(
            "cancel_task",
            "Cancel a pending or assigned execution by ID.",
        ),
        definition("get_task", "Read the current stored task details by ID."),
        listing::definition(),
        updates::definition(),
    ]
}
