//! Continue an explicitly selected session using the native resume lifecycle.
use super::{
    conversation_http::ResumeEndpoint, conversation_runtime::Runtime, conversations::Database,
};
use crate::{
    http::{Header, Request},
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn definition() -> Value {
    json::parse(r#"{"name":"send_message","description":"Continue an existing session in an explicit workspace. Remote workers return a queued task_id; local agents may return a completed response. Read the same conversation_id with get_messages.","inputSchema":{"type":"object","properties":{"codebase_id":{"type":"string","minLength":1,"maxLength":512},"conversation_id":{"type":"string","minLength":1,"maxLength":512},"message":{"type":"string","minLength":1,"maxLength":524288},"agent":{"type":"string","minLength":1,"maxLength":256},"model":{"type":"string","minLength":1,"maxLength":512},"model_ref":{"type":"string","minLength":1,"maxLength":512},"worker_personality":{"type":"string","minLength":1,"maxLength":256}},"required":["codebase_id","conversation_id","message"],"additionalProperties":false}}"#).expect("static message submission schema")
}
pub fn async_definition() -> Value {
    let Value::Object(mut value) = definition() else {
        unreachable!()
    };
    value.insert("name".into(), Value::String("send_message_async".into()));
    value.insert("description".into(), Value::String("Queue a message for a remote worker in an existing workspace session. Returns task_id immediately after persistence and notification; never invokes a local agent.".into()));
    Value::Object(value)
}
fn request(args: &Object) -> Result<Request, HandlerError> {
    if args.keys().any(|key| {
        !matches!(
            key.as_str(),
            "codebase_id"
                | "conversation_id"
                | "message"
                | "agent"
                | "model"
                | "model_ref"
                | "worker_personality"
        )
    }) {
        return Err(HandlerError::InvalidParams);
    }
    let text = |key, max| {
        let Some(Value::String(value)) = args.get(key) else {
            return Err(HandlerError::InvalidParams);
        };
        if value.trim().is_empty() || value.len() > max || value.contains('\0') {
            return Err(HandlerError::InvalidParams);
        }
        Ok(value.as_str())
    };
    let workspace = super::mcp_ralph::encode_id(text("codebase_id", 512)?)?;
    let session = super::mcp_ralph::encode_id(text("conversation_id", 512)?)?;
    let mut body = Object::from([(
        "prompt".into(),
        Value::String(text("message", 512 * 1024)?.into()),
    )]);
    for (key, max) in [
        ("agent", 256),
        ("model", 512),
        ("model_ref", 512),
        ("worker_personality", 256),
    ] {
        if args.contains_key(key) {
            body.insert(key.into(), Value::String(text(key, max)?.into()));
        }
    }
    Ok(Request {
        method: "POST".into(),
        target: format!("/v1/agent/workspaces/{workspace}/sessions/{session}/resume"),
        headers: vec![Header {
            name: "content-type".into(),
            value: b"application/json".to_vec(),
        }],
        trailers: vec![],
        body: json::encode(&Value::Object(body)).into_bytes(),
    })
}
pub fn invoke<A>(
    args: &Object,
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
    queued_only: bool,
) -> Result<Object, HandlerError> {
    let request = request(args)?;
    let reads = Database::from_config(&runtime.database).map_err(|_| HandlerError::Unavailable)?;
    let mut writes =
        Database::from_config(&runtime.database).map_err(|_| HandlerError::Unavailable)?;
    let mut endpoint = ResumeEndpoint {
        identity,
        opa: &runtime.opa,
        roles: &runtime.roles,
        reads: &reads,
        writes: &mut writes,
        workers: &runtime.workers,
        routing: &runtime.routing,
        local_bearer: runtime.local_bearer.as_deref(),
        local_runtime: runtime.local_runtime.as_ref(),
    };
    let response = if queued_only {
        endpoint.handle_queued(&request, now)
    } else {
        endpoint.handle(&request, now)
    }
    .ok_or(HandlerError::Unavailable)?;
    match response.status {
        401 => return Err(HandlerError::Unauthorized),
        403 => return Err(HandlerError::Forbidden),
        413 | 422 => return Err(HandlerError::InvalidParams),
        _ => (),
    }
    let Value::Object(mut body) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| HandlerError::Unavailable)?)
            .map_err(|_| HandlerError::Unavailable)?
    else {
        return Err(HandlerError::Unavailable);
    };
    body.insert("conversation_id".into(), args["conversation_id"].clone());
    if queued_only && (200..300).contains(&response.status) {
        body.insert("status".into(), Value::String("queued".into()));
        body.insert("run_id".into(), Value::Null);
    }
    for (header, key) in [
        ("X-CodeTether-Notification-Errors", "notification_errors"),
        ("X-CodeTether-Cache-Errors", "cache_errors"),
    ] {
        if let Some((_, value)) = response.headers.iter().find(|(name, _)| name == header) {
            body.insert(key.into(), Value::String(value.clone()));
        }
    }
    super::mcp_registry::output(!(200..300).contains(&response.status), body)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn external_metadata_cannot_be_forwarded_by_mcp_messages() {
        let Value::Object(base) = json::parse(
            r#"{"codebase_id":"space","conversation_id":"session","message":"Continue"}"#,
        )
        .unwrap() else {
            panic!()
        };
        assert!(request(&base).is_ok());
        let Value::Object(forged) =
            json::parse(include_str!("../../tests/fixtures/external_metadata.json")).unwrap()
        else {
            panic!()
        };
        for (key, value) in forged.iter() {
            let mut args = base.clone();
            args.insert(key.clone(), value.clone());
            assert!(request(&args).is_err(), "accepted {key}");
        }
        let mut args = base;
        args.insert("metadata".into(), Value::Object(forged));
        assert!(request(&args).is_err());
    }
    #[test]
    fn validates_explicit_session_and_preserves_message_text() {
        let parse = |raw| {
            let Value::Object(v) = json::parse(raw).unwrap() else {
                panic!()
            };
            v
        };
        let request=request(&parse(r#"{"codebase_id":"w?x","conversation_id":"s%","message":"  Hello\nworld  ","model_ref":"provider:model"}"#)).unwrap();
        assert_eq!(
            request.target,
            "/v1/agent/workspaces/w%3Fx/sessions/s%25/resume"
        );
        let Value::Object(body) = json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(body["prompt"], Value::String("  Hello\nworld  ".into()));
        for raw in [
            r#"{"message":"hi"}"#,
            r#"{"codebase_id":"w","conversation_id":"s","message":" "}"#,
            r#"{"codebase_id":"w","conversation_id":"s","message":"hi","tenant_id":"other"}"#,
            r#"{"codebase_id":"w","conversation_id":"s","message":"hi","model":null}"#,
            r#"{"codebase_id":"w","conversation_id":"s/x","message":"hi"}"#,
        ] {
            assert!(super::request(&parse(raw)).is_err());
        }
    }
}
