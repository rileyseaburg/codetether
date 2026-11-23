//! Memory commands share the native MCP authentication and tenant policy context.
use super::{execution_claim::Error, loop_http::Services};
use crate::{
    agent_memory,
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
};
pub fn definition() -> Value {
    json::parse(r#"{"name":"agent_memory","description":"Store, retrieve, list, or delete lowercase key-value memory shared within your authenticated tenant. Commands: 'store value as key', 'get key', 'list keys', 'delete key'. Memory persists across restarts.","inputSchema":{"type":"object","properties":{"command":{"type":"string","maxLength":16384}},"required":["command"],"additionalProperties":false}}"#).expect("static memory schema")
}
pub fn invoke(
    args: &Object,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Result<Object, HandlerError> {
    let Some(Value::String(text)) = args.get("command") else {
        return Err(HandlerError::InvalidParams);
    };
    if args.len() != 1 {
        return Err(HandlerError::InvalidParams);
    }
    let command = agent_memory::parse(text).map_err(|_| HandlerError::InvalidParams)?;
    let permission = if command.writes() {
        "agent:write"
    } else {
        "agent:read"
    };
    let tenant = super::mcp_registry::authorize(identity, &services, permission)?;
    let result = super::agent_memory::run(services.database, &tenant, &command, |_| {
        match super::mcp_registry::authorize(identity, &services, permission) {
            Ok(current) if current == tenant => Ok(()),
            Err(HandlerError::Unavailable) => Err(Error::Unavailable),
            _ => Err(Error::Forbidden),
        }
    });
    match result {
        Ok(Some(text)) => {
            super::mcp_registry::output(false, Object::from([("text".into(), Value::String(text))]))
        }
        Ok(None) => super::mcp_registry::output(
            true,
            Object::from([(
                "error".into(),
                Value::String("Tenant memory not found".into()),
            )]),
        ),
        Err(Error::Conflict) => super::mcp_registry::output(
            true,
            Object::from([(
                "error".into(),
                Value::String(
                    "Tenant memory is limited to 1000 keys; delete a key before adding another."
                        .into(),
                ),
            )]),
        ),
        Err(Error::Invalid) => Err(HandlerError::InvalidParams),
        Err(Error::Forbidden) => Err(HandlerError::Forbidden),
        _ => Err(HandlerError::Unavailable),
    }
}
