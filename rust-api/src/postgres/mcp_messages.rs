//! Session-scoped MCP history from the same durable source as the web API.
use super::{conversation_runtime::Runtime, conversations::Database};
use crate::{
    http::Request,
    json::{Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
};
pub fn definition() -> Value {
    crate::json::parse(r#"{"name":"get_messages","description":"Read persisted session messages, oldest first, in an explicitly selected workspace. conversation_id is the native session ID. Returns canonical message records with roles, content, and model metadata.","inputSchema":{"type":"object","properties":{"codebase_id":{"type":"string","minLength":1,"maxLength":512},"conversation_id":{"type":"string","minLength":1,"maxLength":512},"limit":{"type":"integer","minimum":1,"maximum":1000,"default":50}},"required":["codebase_id","conversation_id"],"additionalProperties":false}}"#).expect("static message schema")
}
fn request(args: &Object) -> Result<Request, HandlerError> {
    if args
        .keys()
        .any(|key| !matches!(key.as_str(), "codebase_id" | "conversation_id" | "limit"))
    {
        return Err(HandlerError::InvalidParams);
    }
    let id = |key| {
        let Some(Value::String(id)) = args.get(key) else {
            return Err(HandlerError::InvalidParams);
        };
        super::mcp_ralph::encode_id(id)
    };
    let workspace = id("codebase_id")?;
    let session = id("conversation_id")?;
    let limit = match args.get("limit") {
        None => 50,
        Some(Value::Number(number)) => number
            .as_str()
            .parse::<u32>()
            .map_err(|_| HandlerError::InvalidParams)?,
        _ => return Err(HandlerError::InvalidParams),
    };
    if !(1..=1000).contains(&limit) {
        return Err(HandlerError::InvalidParams);
    }
    Ok(Request {
        method: "GET".into(),
        target: format!(
            "/v1/agent/workspaces/{workspace}/sessions/{session}/messages?limit={limit}"
        ),
        headers: vec![],
        trailers: vec![],
        body: vec![],
    })
}
pub fn invoke<A>(
    args: &Object,
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
) -> Result<Object, HandlerError> {
    let request = request(args)?;
    let database =
        Database::from_config(&runtime.database).map_err(|_| HandlerError::Unavailable)?;
    let response =
        super::conversation_http::read(&request, identity, &runtime.opa, &runtime.roles, &database)
            .ok_or(HandlerError::Unavailable)?;
    match response.status {
        401 => return Err(HandlerError::Unauthorized),
        403 => return Err(HandlerError::Forbidden),
        500..=599 => return Err(HandlerError::Unavailable),
        _ => (),
    }
    let Value::Object(mut body) = crate::json::parse(
        std::str::from_utf8(&response.body).map_err(|_| HandlerError::Unavailable)?,
    )
    .map_err(|_| HandlerError::Unavailable)?
    else {
        return Err(HandlerError::Unavailable);
    };
    if response.status == 200 {
        let Some(Value::Array(messages)) = body.get("messages") else {
            return Err(HandlerError::Unavailable);
        };
        let total = messages.len();
        body.insert("total".into(), Value::from(total as u64));
        body.insert("success".into(), Value::Bool(true));
    }
    super::mcp_registry::output(response.status != 200, body)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_requires_explicit_scope_and_bounds_limit() {
        let parse = |s| {
            let Value::Object(value) = crate::json::parse(s).unwrap() else {
                panic!()
            };
            value
        };
        let valid = parse(r#"{"codebase_id":"workspace?x","conversation_id":"session%25"}"#);
        assert_eq!(
            request(&valid).unwrap().target,
            "/v1/agent/workspaces/workspace%3Fx/sessions/session%2525/messages?limit=50"
        );
        for raw in [
            r#"{}"#,
            r#"{"conversation_id":"s"}"#,
            r#"{"codebase_id":"w","conversation_id":"s","limit":0}"#,
            r#"{"codebase_id":"w","conversation_id":"s","limit":1001}"#,
            r#"{"codebase_id":"w","conversation_id":"s","limit":"5"}"#,
            r#"{"codebase_id":"w","conversation_id":"s/x"}"#,
            r#"{"codebase_id":"w","conversation_id":"s","tenant_id":"other"}"#,
        ] {
            assert!(matches!(
                request(&parse(raw)),
                Err(HandlerError::InvalidParams)
            ));
        }
    }
}
