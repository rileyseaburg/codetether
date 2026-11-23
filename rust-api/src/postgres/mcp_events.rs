//! Caller-asserted events use existing MCP and ordinary workspace permissions.
use super::{conversation_runtime::Runtime, execution_claim::Error, rule_events::Event};
use crate::{
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn definition() -> Value {
    json::parse(r#"{"name":"publish_event","description":"Record a caller-asserted event in a workspace and evaluate its matching event rules. Repeat the exact same event_id, workspace, type and data while status is pending. The event ID is scoped to your authenticated identity; changed contents conflict. This is not proof of an external billing or provider event.","inputSchema":{"type":"object","properties":{"event_id":{"type":"string","maxLength":255},"codebase_id":{"type":"string","maxLength":1024},"event_type":{"type":"string","maxLength":256},"data":{}},"required":["event_id","codebase_id","event_type","data"],"additionalProperties":false}}"#).expect("static event schema")
}
pub fn invoke<A>(
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    args: &Object,
    now: &Timestamp,
) -> Result<Object, HandlerError> {
    if args.len() != 4 {
        return Err(HandlerError::InvalidParams);
    }
    let field = |key| match args.get(key) {
        Some(Value::String(s)) => Ok(s.as_str()),
        _ => Err(HandlerError::InvalidParams),
    };
    let event = Event {
        id: field("event_id")?,
        workspace: field("codebase_id")?,
        kind: field("event_type")?,
        data: args.get("data").ok_or(HandlerError::InvalidParams)?,
    };
    match runtime.submit_rule_event(identity, event, now) {
        Ok(body) => super::mcp_registry::output(false, body),
        Err(Error::Invalid) => Err(HandlerError::InvalidParams),
        Err(Error::Forbidden) => Err(HandlerError::Forbidden),
        Err(Error::Conflict) => super::mcp_registry::output(
            true,
            Object::from([(
                "error".into(),
                Value::String("event_id already has different contents".into()),
            )]),
        ),
        _ => Err(HandlerError::Unavailable),
    }
}
