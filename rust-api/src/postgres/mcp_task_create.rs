//! MCP and legacy HTTP task submission through the native execution transaction.
use super::conversation_runtime::Runtime;
use crate::{
    http::{Header, Request},
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn definition() -> Value {
    json::parse(r#"{"name":"create_task","description":"Queue a task in an explicitly selected workspace. Workers claim the durable task and create execution runs. Returns task_id for polling; do not retry an unknown commit without reconciling that ID.","inputSchema":{"type":"object","properties":{"codebase_id":{"type":"string","minLength":1,"maxLength":1024},"title":{"type":"string","minLength":1,"maxLength":1024},"description":{"type":"string","maxLength":524288},"agent_type":{"type":"string","minLength":1,"maxLength":256},"priority":{"type":"integer"},"notify_email":{"type":"string","format":"email","maxLength":254},"deadline_seconds":{"type":"integer","minimum":1,"maximum":604800},"model":{"type":"string"},"model_ref":{"type":"string"},"worker_personality":{"type":"string"},"target_agent_name":{"type":"string"}},"required":["codebase_id","title"],"additionalProperties":false}}"#).expect("static task schema")
}
pub(super) fn normalize(args: &Object) -> Result<Object, ()> {
    if args.keys().any(|key| {
        !matches!(
            key.as_str(),
            "codebase_id"
                | "title"
                | "description"
                | "agent_type"
                | "priority"
                | "deadline_seconds"
                | "notify_email"
                | "model"
                | "model_ref"
                | "worker_personality"
                | "target_agent_name"
        )
    }) {
        return Err(());
    }
    let mut body = args.clone();
    let workspace = body.remove("codebase_id").ok_or(())?;
    let title = body.get("title").cloned().ok_or(())?;
    let prompt = match body.remove("description") {
        None => title,
        Some(Value::String(text)) if text.is_empty() => title,
        Some(value) => value,
    };
    body.insert("workspace_id".into(), workspace);
    body.insert("prompt".into(), prompt);
    Ok(body)
}
pub(super) fn project(task: &crate::execution::AgentTask) -> Value {
    let Value::Object(mut body) = super::execution_rest::legacy_task(task, true) else {
        unreachable!()
    };
    body.insert("success".into(), Value::Bool(true));
    let run_id = if let Value::Object(fields) = task.to_value() {
        match fields.get("metadata") {
            Some(Value::Object(metadata)) => metadata
                .get("initial_run_id")
                .cloned()
                .unwrap_or(Value::Null),
            _ => Value::Null,
        }
    } else {
        Value::Null
    };
    body.insert("run_id".into(), run_id);
    if let Value::Object(fields) = task.to_value() {
        for key in ["model", "model_ref", "target_agent_name"] {
            body.insert(key.into(), fields.get(key).cloned().unwrap_or(Value::Null));
        }
    }
    Value::Object(body)
}
pub fn invoke<A>(
    args: &Object,
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Result<Object, HandlerError> {
    let request = Request {
        method: "POST".into(),
        target: "/mcp/v1/tasks".into(),
        headers: vec![Header {
            name: "content-type".into(),
            value: b"application/json".to_vec(),
        }],
        trailers: vec![],
        body: json::encode(&Value::Object(args.clone())).into_bytes(),
    };
    let response = super::execution_create_http::handle(
        &request,
        identity,
        super::execution_create_http::Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
            routing: &runtime.routing,
            workers: &runtime.workers,
            publisher: |task: &crate::execution::AgentTask| {
                runtime.execution_publisher.publish(task)
            },
        },
        now,
    );
    match response.status {
        401 => return Err(HandlerError::Unauthorized),
        403 => return Err(HandlerError::Forbidden),
        413 | 422 => return Err(HandlerError::InvalidParams),
        _ => (),
    }
    let mut body =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| HandlerError::Unavailable)?)
            .map_err(|_| HandlerError::Unavailable)?;
    if let Value::Object(ref mut fields) = body {
        for (header, key) in [
            ("X-CodeTether-Publication-Errors", "publication_errors"),
            ("X-CodeTether-Notification-Errors", "notification_errors"),
            ("X-CodeTether-Workers-Notified", "workers_notified"),
        ] {
            if let Some((_, value)) = response.headers.iter().find(|(name, _)| name == header) {
                fields.insert(key.into(), Value::String(value.clone()));
            }
        }
    }
    let Value::Object(body) = body else {
        return Err(HandlerError::Unavailable);
    };
    super::mcp_registry::output(response.status != 201, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn external_metadata_cannot_be_forwarded_by_mcp_creation() {
        let Value::Object(base) = json::parse(r#"{"codebase_id":"space","title":"Work"}"#).unwrap()
        else {
            panic!()
        };
        let Value::Object(forged) =
            json::parse(include_str!("../../tests/fixtures/external_metadata.json")).unwrap()
        else {
            panic!()
        };
        for (key, value) in forged.iter() {
            let mut args = base.clone();
            args.insert(key.clone(), value.clone());
            assert!(normalize(&args).is_err(), "accepted {key}");
        }
        let mut args = base;
        args.insert("metadata".into(), Value::Object(forged));
        assert!(normalize(&args).is_err());
    }
    #[test]
    fn task_submission_requires_workspace_and_rejects_identity_injection() {
        let Value::Object(base) = json::parse(r#"{"codebase_id":"space","title":"Work"}"#).unwrap()
        else {
            panic!()
        };
        let normalized = normalize(&base).unwrap();
        assert_eq!(normalized["workspace_id"], Value::String("space".into()));
        assert_eq!(normalized["prompt"], Value::String("Work".into()));
        let mut missing = base.clone();
        missing.remove("codebase_id");
        assert!(normalize(&missing).is_err());
        for key in ["tenant_id", "_user_id", "metadata", "workspace_id"] {
            let mut forged = base.clone();
            forged.insert(key.into(), Value::String("forged".into()));
            assert!(normalize(&forged).is_err());
        }
        let mut description = base.clone();
        description.insert("description".into(), Value::String("Prompt".into()));
        assert_eq!(
            normalize(&description).unwrap()["prompt"],
            Value::String("Prompt".into())
        );
    }
}
