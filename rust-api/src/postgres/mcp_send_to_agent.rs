//! Named-agent submissions use the same authorized durable task pipeline.
use super::conversation_runtime::Runtime;
use crate::{
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn definition() -> Value {
    json::parse(r#"{"name":"send_to_agent","description":"Queue a task for an exact agent name in an explicit workspace. Offline recipients remain queued. Worker claims enforce the stored target name. Use task_id to poll; use session messaging for conversation continuity.","inputSchema":{"type":"object","properties":{"agent_name":{"type":"string","minLength":1,"maxLength":256},"codebase_id":{"type":"string","minLength":1,"maxLength":1024},"message":{"type":"string","minLength":1,"maxLength":524288},"priority":{"type":"integer"},"notify_email":{"type":"string","format":"email","maxLength":254},"deadline_seconds":{"type":"integer","minimum":1,"maximum":604800},"model":{"type":"string"},"model_ref":{"type":"string"},"worker_personality":{"type":"string"}},"required":["agent_name","codebase_id","message"],"additionalProperties":false}}"#).expect("static named agent schema")
}
fn task_arguments(args: &Object) -> Result<Object, HandlerError> {
    if args.keys().any(|key| {
        !matches!(
            key.as_str(),
            "agent_name"
                | "codebase_id"
                | "message"
                | "priority"
                | "deadline_seconds"
                | "notify_email"
                | "model"
                | "model_ref"
                | "worker_personality"
        )
    }) {
        return Err(HandlerError::InvalidParams);
    }
    let Some(Value::String(agent)) = args.get("agent_name") else {
        return Err(HandlerError::InvalidParams);
    };
    let Some(Value::String(message)) = args.get("message") else {
        return Err(HandlerError::InvalidParams);
    };
    if agent.trim().is_empty()
        || agent.len() > 256
        || agent.chars().any(char::is_control)
        || message.trim().is_empty()
        || message.len() > 512 * 1024
        || message.contains('\0')
    {
        return Err(HandlerError::InvalidParams);
    }
    let mut task = args.clone();
    task.remove("agent_name");
    task.remove("message");
    task.insert("target_agent_name".into(), Value::String(agent.clone()));
    task.insert("description".into(), Value::String(message.clone()));
    task.insert("agent_type".into(), Value::String("general".into()));
    task.insert(
        "title".into(),
        Value::String(format!(
            "To {agent}: {}",
            message.chars().take(40).collect::<String>()
        )),
    );
    Ok(task)
}
pub fn invoke<A>(
    args: &Object,
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Result<Object, HandlerError> {
    super::mcp_task_create::invoke(&task_arguments(args)?, runtime, identity, now)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn named_submission_retains_exact_target_and_bounds_unicode_title() {
        let args = Object::from([
            ("agent_name".into(), Value::String("reviewer".into())),
            ("message".into(), Value::String("🦀".repeat(100))),
            ("codebase_id".into(), Value::String("workspace".into())),
        ]);
        let task = task_arguments(&args).unwrap();
        assert_eq!(task["target_agent_name"], Value::String("reviewer".into()));
        assert_eq!(task["description"], args["message"]);
        assert_eq!(
            task["title"],
            Value::String(format!("To reviewer: {}", "🦀".repeat(40)))
        );
        for key in [
            "tenant_id",
            "metadata",
            "conversation_id",
            "target_agent_name",
        ] {
            let mut forged = args.clone();
            forged.insert(key.into(), Value::String("injected".into()));
            assert_eq!(task_arguments(&forged), Err(HandlerError::InvalidParams));
        }
        for agent in ["", " ", "agent\nother"] {
            let mut invalid = args.clone();
            invalid.insert("agent_name".into(), Value::String(agent.into()));
            assert_eq!(task_arguments(&invalid), Err(HandlerError::InvalidParams));
        }
    }
}
