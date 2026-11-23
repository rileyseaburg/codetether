//! Stateless legacy agent functions through authenticated MCP tools.
use super::loop_http::Services;
use crate::{
    builtin_agents,
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
};
pub fn definitions() -> Vec<Value> {
    let Value::Array(values)=json::parse(r#"[
 {"name":"calculate","description":"Perform bounded arithmetic from a text command: add, subtract, multiply, divide, square, or square root. Uses the first one or two decimal numbers; this is not an expression evaluator.","inputSchema":{"type":"object","properties":{"text":{"type":"string","maxLength":16384}},"required":["text"],"additionalProperties":false}},
 {"name":"analyze_text","description":"Count words, period-delimited sentences, Unicode characters, and average word length.","inputSchema":{"type":"object","properties":{"text":{"type":"string","maxLength":16384}},"required":["text"],"additionalProperties":false}}
 ]"#).expect("static builtin schemas")else{unreachable!()};
    values
}
pub fn invoke(
    name: &str,
    args: &Object,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Result<Object, HandlerError> {
    let tenant = super::mcp_registry::authorize(identity, &services, "agent:execute")?;
    let Some(Value::String(text)) = args.get("text") else {
        return Err(HandlerError::InvalidParams);
    };
    if args.len() != 1 {
        return Err(HandlerError::InvalidParams);
    }
    let result = match name {
        "calculate" => builtin_agents::calculate(text),
        "analyze_text" => builtin_agents::analyze(text),
        _ => return Err(HandlerError::Unsupported),
    };
    let text = match result {
        Ok(text) => text,
        Err(builtin_agents::Error::InvalidInput) => return Err(HandlerError::InvalidParams),
        Err(builtin_agents::Error::NonFinite) => {
            return super::mcp_registry::output(
                true,
                Object::from([(
                    "error".into(),
                    Value::String(
                        "Calculation requires finite numbers and a finite result.".into(),
                    ),
                )]),
            );
        }
    };
    if super::mcp_registry::authorize(identity, &services, "agent:execute")? != tenant {
        return Err(HandlerError::Forbidden);
    }
    super::mcp_registry::output(false, Object::from([("text".into(), Value::String(text))]))
}
