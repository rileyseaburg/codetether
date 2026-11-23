//! Ralph MCP tools call the native API implementation with the verified caller.
use super::{conversation_runtime::Runtime, loop_http::Services};
use crate::{
    http::{Header, Request, Response},
    json::{self, Object, Value},
    mcp::{Request as Call, dispatch::HandlerError},
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
struct Verified<'a>(&'a Object);
impl IdentityVerifier for Verified<'_> {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
pub fn invoke<A>(
    call: &Call,
    user: &Object,
    runtime: &Runtime<A>,
    now: &Timestamp,
) -> Option<Result<Object, HandlerError>> {
    if call.method == "tools/list" {
        return Some(Ok(Object::from([("tools".into(), definitions())])));
    }
    if call.method != "tools/call" {
        return None;
    }
    let Some(Value::String(name)) = call.params.get("name") else {
        return None;
    };
    if !matches!(
        name.as_str(),
        "ralph_get_run" | "ralph_list_runs" | "ralph_cancel_run" | "prd_chat" | "prd_list_sessions"
    ) {
        return None;
    }
    Some((|| {
        if call
            .params
            .keys()
            .any(|k| !matches!(k.as_str(), "_meta" | "name" | "arguments"))
        {
            return Err(HandlerError::InvalidParams);
        }
        let empty = Object::new();
        let args = match call.params.get("arguments") {
            Some(Value::Object(o)) => o,
            None => &empty,
            _ => return Err(HandlerError::InvalidParams),
        };
        let target = target(name, args)?;
        let request = Request {
            method: if matches!(name.as_str(), "ralph_cancel_run" | "prd_chat") {
                "POST"
            } else {
                "GET"
            }
            .into(),
            target,
            headers: if name == "prd_chat" {
                vec![Header {
                    name: "content-type".into(),
                    value: b"application/json".to_vec(),
                }]
            } else {
                vec![]
            },
            trailers: vec![],
            body: if name == "prd_chat" {
                json::encode(&Value::Object(args.clone())).into_bytes()
            } else {
                vec![]
            },
        };
        let services = Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
        };
        let response = if name == "prd_chat" {
            super::prd_chat::handle(runtime, &request, &Verified(user), now)
        } else if name == "prd_list_sessions" {
            super::prd_sessions::handle(&request, &Verified(user), services)
        } else if name == "ralph_cancel_run" {
            super::ralph_cancel::handle(runtime, &request, &Verified(user), now)
        } else {
            super::ralph_runs::handle(
                &request,
                &Verified(user),
                Services {
                    database: &runtime.database,
                    opa: &runtime.opa,
                    roles: &runtime.roles,
                },
                now,
            )
        };
        output(response, name, args)
    })())
}
fn target(name: &str, args: &Object) -> Result<String, HandlerError> {
    let invalid = || HandlerError::InvalidParams;
    if name == "prd_chat" {
        return Ok(super::prd_chat::PATH.into());
    }
    if name == "prd_list_sessions" {
        if args
            .keys()
            .any(|k| !matches!(k.as_str(), "codebase_id" | "limit"))
        {
            return Err(invalid());
        }
        let Some(Value::String(id)) = args.get("codebase_id") else {
            return Err(invalid());
        };
        let encoded = encode_id(id)?;
        let limit = match args.get("limit") {
            None => 20,
            Some(Value::Number(n)) => n.as_str().parse::<u32>().map_err(|_| invalid())?,
            _ => return Err(invalid()),
        };
        if !(1..=200).contains(&limit) {
            return Err(invalid());
        }
        return Ok(format!("/v1/ralph/chat/sessions/{encoded}?limit={limit}"));
    }
    if matches!(name, "ralph_get_run" | "ralph_cancel_run") {
        let Some(Value::String(id)) = args.get("run_id") else {
            return Err(invalid());
        };
        if args.len() != 1 {
            return Err(invalid());
        }
        let encoded = encode_id(id)?;
        Ok(format!(
            "/v1/ralph/runs/{encoded}{}",
            if name == "ralph_cancel_run" {
                "/cancel"
            } else {
                ""
            }
        ))
    } else {
        if args
            .keys()
            .any(|k| !matches!(k.as_str(), "status" | "limit"))
        {
            return Err(invalid());
        }
        let limit = match args.get("limit") {
            None => 20,
            Some(Value::Number(n)) => n.as_str().parse::<u32>().map_err(|_| invalid())?,
            _ => return Err(invalid()),
        };
        if !(1..=200).contains(&limit) {
            return Err(invalid());
        }
        let mut target = format!("/v1/ralph/runs?limit={limit}");
        if let Some(status) = args.get("status") {
            let Value::String(status) = status else {
                return Err(invalid());
            };
            if !matches!(
                status.as_str(),
                "pending" | "running" | "completed" | "failed" | "cancelled"
            ) {
                return Err(invalid());
            }
            target.push_str("&status=");
            target.push_str(status);
        }
        Ok(target)
    }
}
fn output(response: Response, name: &str, args: &Object) -> Result<Object, HandlerError> {
    match response.status {
        401 => return Err(HandlerError::Unauthorized),
        403 => return Err(HandlerError::Forbidden),
        500..=599 if !matches!(name, "ralph_cancel_run" | "prd_chat") => {
            return Err(HandlerError::Unavailable);
        }
        _ => (),
    }
    let mut body =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| HandlerError::Unavailable)?)
            .map_err(|_| HandlerError::Unavailable)?;
    if name == "ralph_list_runs" && response.status == 200 {
        body = Value::Object(Object::from([("runs".into(), body)]));
    }
    if name == "ralph_cancel_run"
        && response.status == 200
        && let Value::Object(ref mut object) = body
    {
        object.insert("success".into(), Value::Bool(true));
        object.insert(
            "message".into(),
            Value::String("Ralph run cancelled".into()),
        );
        if let Some((_, count)) = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("X-CodeTether-Publication-Errors"))
        {
            object.insert("publication_errors".into(), Value::String(count.clone()));
        }
    }
    if name == "prd_chat"
        && response.status == 200
        && let Value::Object(ref mut object) = body
    {
        object.insert("success".into(), Value::Bool(true));
        let conversation = match args.get("conversation_id") {
            Some(Value::String(s)) if !s.is_empty() => s.as_str(),
            _ => "prd-builder",
        };
        object.insert("conversation_id".into(), Value::String(conversation.into()));
        object.insert(
            "message".into(),
            Value::String("PRD chat message submitted. Poll the task for the AI response.".into()),
        );
        if let Some((_, count)) = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("X-CodeTether-Publication-Errors"))
        {
            object.insert("publication_errors".into(), Value::String(count.clone()));
        }
    }
    Ok(Object::from([
        ("resultType".into(), Value::String("complete".into())),
        ("isError".into(), Value::Bool(response.status != 200)),
        (
            "content".into(),
            Value::Array(vec![Value::Object(Object::from([
                ("type".into(), Value::String("text".into())),
                ("text".into(), Value::String(json::encode(&body))),
            ]))]),
        ),
        ("structuredContent".into(), body),
    ]))
}
fn definitions() -> Value {
    json::parse(r#"[
 {"name":"prd_chat","description":"Submit a message for AI-assisted PRD creation. Reuse conversation_id and codebase_id to continue a workspace chat.","inputSchema":{"type":"object","properties":{"message":{"type":"string","minLength":1},"conversation_id":{"type":"string"},"codebase_id":{"type":"string"},"model":{"type":"string"},"worker_id":{"type":"string"},"history":{"type":"array","items":{"type":"object","properties":{"role":{"type":"string"},"content":{"type":"string"}},"additionalProperties":false}}},"required":["message"],"additionalProperties":false}},
 {"name":"prd_list_sessions","description":"List PRD chats in an explicitly selected workspace.","inputSchema":{"type":"object","properties":{"codebase_id":{"type":"string","minLength":1,"maxLength":255},"limit":{"type":"integer","minimum":1,"maximum":200,"default":20}},"required":["codebase_id"],"additionalProperties":false}},
 {"name":"ralph_cancel_run","description":"Cancel a Ralph run and revoke its active child execution leases.","inputSchema":{"type":"object","properties":{"run_id":{"type":"string","minLength":1,"maxLength":512}},"required":["run_id"],"additionalProperties":false}},
 {"name":"ralph_get_run","description":"Read a Ralph run in your tenant.","inputSchema":{"type":"object","properties":{"run_id":{"type":"string","minLength":1,"maxLength":512}},"required":["run_id"],"additionalProperties":false}},
 {"name":"ralph_list_runs","description":"List Ralph runs in your tenant, newest first.","inputSchema":{"type":"object","properties":{"status":{"type":"string","enum":["pending","running","completed","failed","cancelled"]},"limit":{"type":"integer","minimum":1,"maximum":200,"default":20}},"additionalProperties":false}}
]"#).expect("static tool schemas")
}

fn encode_id(id: &str) -> Result<String, HandlerError> {
    if id.is_empty() || id.len() > 512 || id.chars().any(char::is_control) || id.contains('/') {
        return Err(HandlerError::InvalidParams);
    }
    let mut encoded = String::new();
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            encoded.push(char::from(b));
        } else {
            use std::fmt::Write;
            write!(&mut encoded, "%{b:02X}").map_err(|_| HandlerError::InvalidParams)?;
        }
    }
    Ok(encoded)
}
