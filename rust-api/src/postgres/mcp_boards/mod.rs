//! Authorized Agent Work Board MCP adapter; HTTP handlers remain the authority.
//! Example: `assert!(codetether_api::postgres::mcp_boards::handles("ticket_get"));`
mod dispatch;
mod schemas_claim;
mod schemas_read;
mod schemas_write;
#[cfg(test)]
mod tests;
use crate::{json::{self, Object, Value}, mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier, postgres::{boards, tickets, ticket_claim, ticket_forgejo, loop_http::Services}};
/// Exact supported names. Example: `assert_eq!(codetether_api::postgres::mcp_boards::TOOL_NAMES.len(), 13);`
pub const TOOL_NAMES: &[&str] = &["board_list", "board_get", "ticket_create", "ticket_list", "ticket_get", "ticket_update", "ticket_transition", "ticket_comment", "ticket_claim", "ticket_heartbeat", "ticket_handoff", "ticket_release", "ticket_link_forgejo"];
/// Recognize only this adapter's tools.
/// Example: `assert!(!codetether_api::postgres::mcp_boards::handles("unknown"));`
pub fn handles(name: &str) -> bool { TOOL_NAMES.contains(&name) }
/// Return static, closed read/write/claim schemas, in that order.
/// Example: `assert_eq!(codetether_api::postgres::mcp_boards::definitions().len(), 13);`
pub fn definitions() -> Vec<Value> {
    let mut tools = schemas_read::definitions();
    tools.extend(schemas_write::definitions());
    tools.extend(schemas_claim::definitions());
    tools
}
/// Invoke with the original verified identity; no caller-supplied tenant is trusted.
/// ```no_run
/// # use codetether_api::{json::Object, policy::access::IdentityVerifier, postgres::{loop_http::Services, mcp_boards::invoke}};
/// fn list(i: &impl IdentityVerifier, s: Services<'_>) { let _ = invoke("board_list", &Object::new(), i, s); }
/// ```
pub fn invoke(name: &str, args: &Object, identity: &impl IdentityVerifier, services: Services<'_>) -> Result<Object, HandlerError> {
    dispatch::invoke(name, args, identity, services)
}
fn validate(name: &str, args: &Object) -> Result<(), HandlerError> {
    let tool = definitions().into_iter().find(|v| matches!(v, Value::Object(o) if o.get("name") == Some(&Value::String(name.into())))).ok_or(HandlerError::Unsupported)?;
    let Value::Object(tool) = tool else { return Err(HandlerError::Unavailable) };
    let Some(Value::Object(schema)) = tool.get("inputSchema") else { return Err(HandlerError::Unavailable) };
    if conforms(&Value::Object(args.clone()), schema) { Ok(()) } else { Err(HandlerError::InvalidParams) }
}
fn conforms(value: &Value, schema: &Object) -> bool {
    let Some(Value::String(kind)) = schema.get("type") else { return false };
    match (kind.as_str(), value) {
        ("string", Value::String(_)) | ("boolean", Value::Bool(_)) => true,
        ("integer", Value::Number(n)) => n.as_str().parse::<i64>().is_ok(),
        ("number", Value::Number(n)) => n.as_str().parse::<f64>().is_ok_and(f64::is_finite),
        ("array", Value::Array(items)) => {
            let Some(Value::Object(item_schema)) = schema.get("items") else { return false };
            items.iter().all(|item| conforms(item, item_schema))
        }
        ("object", Value::Object(object)) => {
            let Some(Value::Object(properties)) = schema.get("properties") else {
                return schema.get("additionalProperties") != Some(&Value::Bool(false));
            };
            if let Some(Value::Array(required)) = schema.get("required") {
                if required.iter().any(|key| !matches!(key, Value::String(k) if object.contains_key(k))) { return false; }
            }
            object.iter().all(|(key, value)| match properties.get(key) {
                Some(Value::Object(property)) => conforms(value, property),
                None => schema.get("additionalProperties") != Some(&Value::Bool(false)),
                _ => false,
            })
        }
        _ => false,
    }
}