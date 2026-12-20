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
    if crate::marketing::spotless::access::permission(name).is_err()
        && !(super::boards::enabled() && super::mcp_boards::handles(name.as_str())) && !matches!(
        name.as_str(),
        "ralph_get_run"
            | "ralph_list_runs"
            | "ralph_cancel_run"
            | "prd_chat"
            | "prd_list_sessions"
            | "ralph_create_run"
            | "list_models"
            | "list_codebases"
            | "get_codebase"
            | "create_codebase"
            | "delete_codebase"
            | "get_queue_stats"
            | "list_task_runs"
            | "search_tools"
            | "get_tool_schema"
            | "get_agent_card"
            | "register_agent"
            | "unregister_agent"
            | "get_agent"
            | "refresh_agent_heartbeat"
            | "discover_agents"
            | "create_task"
            | "get_messages"
            | "send_message"
            | "send_message_async"
            | "send_to_agent"
            | "media_session"
            | "calculate"
            | "analyze_text"
            | "agent_memory"
            | "publish_event"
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
        if name == "publish_event" {
            return super::mcp_events::invoke(runtime,&Verified(user),args,now);
        }
        if name == "agent_memory" {
            return super::mcp_memory::invoke(args,&Verified(user),Services {database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles});
        }
        if matches!(name.as_str(), "calculate" | "analyze_text") {
            return super::mcp_builtin::invoke(name,args,&Verified(user),Services {database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles});
        }
        if name == "media_session" {
            let config=super::voice_http::Config::from_env().ok();
            return super::mcp_media::invoke(args,&Verified(user),Services {database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},config.as_ref());
        }
        if crate::marketing::spotless::access::permission(name).is_ok() {
            return super::mcp_spotless::invoke(name,args,runtime,&Verified(user));
        }
        if matches!(
            name.as_str(),
            "list_codebases" | "get_codebase" | "create_codebase" | "delete_codebase"
        ) {
            return super::mcp_workspaces::invoke(name, args, runtime, &Verified(user), now);
        }
        if matches!(name.as_str(), "get_queue_stats" | "list_task_runs") {
            return super::mcp_queue::invoke(
                name,
                args,
                &Verified(user),
                Services {
                    database: &runtime.database,
                    opa: &runtime.opa,
                    roles: &runtime.roles,
                },
            );
        }
        if matches!(name.as_str(), "search_tools" | "get_tool_schema") {
            let mut catalog = crate::mcp::task_tools::definitions();
            let Value::Array(extensions) = definitions() else {
                return Err(HandlerError::Unavailable);
            };
            catalog.extend(extensions);
            return crate::mcp::catalog::invoke(name, args, catalog);
        }
        if name == "get_agent_card" {
            return crate::mcp::agent_card::invoke(
                args,
                runtime
                    .mcp
                    .as_ref()
                    .and_then(|config| config.agent_card.as_ref()),
            );
        }
        if matches!(
            name.as_str(),
            "register_agent" | "unregister_agent" | "get_agent" | "refresh_agent_heartbeat"
        ) {
            return super::mcp_registry::invoke(
                name,
                args,
                &Verified(user),
                Services {
                    database: &runtime.database,
                    opa: &runtime.opa,
                    roles: &runtime.roles,
                },
                runtime
                    .mcp
                    .as_ref()
                    .and_then(|config| config.registry.as_ref()),
                now,
            );
        }
        if name == "send_to_agent" {
            return super::mcp_send_to_agent::invoke(args, runtime, &Verified(user), now);
        }
        if matches!(name.as_str(), "send_message" | "send_message_async") {
            return super::mcp_send_message::invoke(args, runtime, &Verified(user), now, name == "send_message_async");
        }
        if name == "get_messages" {
            return super::mcp_messages::invoke(args, runtime, &Verified(user));
        }
        if name == "create_task" {
            return super::mcp_task_create::invoke(args, runtime, &Verified(user), now);
        }
        if name == "discover_agents" {
            return super::mcp_agent_discovery::invoke(args, runtime, &Verified(user), now);
        }
        if name == "list_models" {
            return super::mcp_models::invoke(
                args,
                &Verified(user),
                Services {
                    database: &runtime.database,
                    opa: &runtime.opa,
                    roles: &runtime.roles,
                },
            );
        }
        if super::boards::enabled() && super::mcp_boards::handles(name.as_str()) {
            return super::mcp_boards::invoke(name.as_str(), args, &Verified(user), Services { database: &runtime.database, opa: &runtime.opa, roles: &runtime.roles });
        }
        let target = target(name, args)?;
        let request = Request {
            method: if matches!(
                name.as_str(),
                "ralph_cancel_run" | "prd_chat" | "ralph_create_run"
            ) {
                "POST"
            } else {
                "GET"
            }
            .into(),
            target,
            headers: if matches!(name.as_str(), "prd_chat" | "ralph_create_run") {
                vec![Header {
                    name: "content-type".into(),
                    value: b"application/json".to_vec(),
                }]
            } else {
                vec![]
            },
            trailers: vec![],
            body: if name == "ralph_create_run" {
                json::encode(&Value::Object(creation(args)?)).into_bytes()
            } else if name == "prd_chat" {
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
        let response = if name == "ralph_create_run" {
            super::ralph_create::handle(runtime, &request, &Verified(user), now)
        } else if name == "prd_chat" {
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
    if name == "ralph_create_run" {
        return Ok(super::ralph_runs::PATH.into());
    }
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
        500..=599 if !matches!(name, "ralph_cancel_run" | "prd_chat" | "ralph_create_run") => {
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
    if name == "ralph_create_run"
        && response.status == 200
        && let Value::Object(mut object) = body
    {
        let project = match args.get("project") {
            Some(Value::String(s)) => s.as_str(),
            _ => return Err(HandlerError::Unavailable),
        };
        body = Value::Object(Object::from([
            ("success".into(), Value::Bool(true)),
            (
                "run_id".into(),
                object.remove("id").ok_or(HandlerError::Unavailable)?,
            ),
            (
                "status".into(),
                object.remove("status").ok_or(HandlerError::Unavailable)?,
            ),
            (
                "current_iteration".into(),
                object
                    .remove("current_iteration")
                    .ok_or(HandlerError::Unavailable)?,
            ),
            (
                "max_iterations".into(),
                object
                    .remove("max_iterations")
                    .ok_or(HandlerError::Unavailable)?,
            ),
            (
                "message".into(),
                Value::String(format!("Ralph run started for project {project}")),
            ),
        ]));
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
    let mut tools=json::parse(r#"[
 {"name":"ralph_create_run","description":"Start a PRD-driven development run in an explicitly selected workspace with an active Ralph poller.","inputSchema":{"type":"object","properties":{"project":{"type":"string","minLength":1},"branch_name":{"type":"string","minLength":1},"description":{"type":"string"},"codebase_id":{"type":"string","minLength":1},"user_stories":{"type":"array","minItems":1,"items":{"type":"object","properties":{"id":{"type":"string"},"title":{"type":"string"},"description":{"type":"string"},"acceptance_criteria":{"type":"array","items":{"type":"string"}},"priority":{"type":"integer"}},"required":["title","description"],"additionalProperties":false}},"max_iterations":{"type":"integer","minimum":1,"maximum":50,"default":10},"model":{"type":"string"},"run_mode":{"type":"string","enum":["sequential","parallel"]},"max_parallel":{"type":"integer","minimum":1,"maximum":10}},"required":["project","branch_name","user_stories","codebase_id"],"additionalProperties":false}},
 {"name":"prd_chat","description":"Submit a message for AI-assisted PRD creation. Reuse conversation_id and codebase_id to continue a workspace chat.","inputSchema":{"type":"object","properties":{"message":{"type":"string","minLength":1},"conversation_id":{"type":"string"},"codebase_id":{"type":"string"},"model":{"type":"string"},"worker_id":{"type":"string"},"history":{"type":"array","items":{"type":"object","properties":{"role":{"type":"string"},"content":{"type":"string"}},"additionalProperties":false}}},"required":["message"],"additionalProperties":false}},
 {"name":"prd_list_sessions","description":"List PRD chats in an explicitly selected workspace.","inputSchema":{"type":"object","properties":{"codebase_id":{"type":"string","minLength":1,"maxLength":255},"limit":{"type":"integer","minimum":1,"maximum":200,"default":20}},"required":["codebase_id"],"additionalProperties":false}},
 {"name":"ralph_cancel_run","description":"Cancel a Ralph run and revoke its active child execution leases.","inputSchema":{"type":"object","properties":{"run_id":{"type":"string","minLength":1,"maxLength":512}},"required":["run_id"],"additionalProperties":false}},
 {"name":"ralph_get_run","description":"Read a Ralph run in your tenant.","inputSchema":{"type":"object","properties":{"run_id":{"type":"string","minLength":1,"maxLength":512}},"required":["run_id"],"additionalProperties":false}},
 {"name":"ralph_list_runs","description":"List Ralph runs in your tenant, newest first.","inputSchema":{"type":"object","properties":{"status":{"type":"string","enum":["pending","running","completed","failed","cancelled"]},"limit":{"type":"integer","minimum":1,"maximum":200,"default":20}},"additionalProperties":false}}
]"#).expect("static tool schemas");
    if let Value::Array(entries) = &mut tools {
        entries.push(super::mcp_memory::definition());
        entries.push(super::mcp_events::definition());
        entries.extend(super::mcp_builtin::definitions());
        entries.push(super::mcp_media::definition());
        entries.push(super::mcp_models::definition());
        entries.push(super::mcp_task_create::definition());
        entries.push(super::mcp_messages::definition());
        entries.push(super::mcp_send_message::definition());
        entries.push(super::mcp_send_message::async_definition());
        entries.push(super::mcp_send_to_agent::definition());
        entries.extend(super::mcp_workspaces::definitions());
        entries.extend(super::mcp_spotless::definitions());
        entries.extend(super::mcp_queue::definitions());
        entries.extend(crate::mcp::catalog::definitions());
        entries.push(crate::mcp::agent_card::definition());
        entries.extend(super::mcp_registry::definitions());
        entries.push(super::mcp_agent_discovery::definition());
        if super::boards::enabled() { entries.extend(super::mcp_boards::definitions()); }
    }
    tools
}

pub(super) fn encode_id(id: &str) -> Result<String, HandlerError> {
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

fn creation(args: &Object) -> Result<Object, HandlerError> {
    let invalid = || HandlerError::InvalidParams;
    if args.keys().any(|k| {
        !matches!(
            k.as_str(),
            "project"
                | "branch_name"
                | "description"
                | "user_stories"
                | "codebase_id"
                | "max_iterations"
                | "model"
                | "run_mode"
                | "max_parallel"
        )
    }) {
        return Err(invalid());
    }
    let required = |key| match args.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Value::String(s.clone())),
        _ => Err(invalid()),
    };
    let project = required("project")?;
    let branch = required("branch_name")?;
    let workspace = required("codebase_id")?;
    let Some(Value::Array(stories)) = args.get("user_stories") else {
        return Err(invalid());
    };
    if stories.is_empty() || stories.len() > 1000 {
        return Err(invalid());
    }
    let mut normalized = Vec::new();
    for (index, story) in stories.iter().enumerate() {
        let Value::Object(story) = story else {
            return Err(invalid());
        };
        if story.keys().any(|k| {
            !matches!(
                k.as_str(),
                "id" | "title" | "description" | "acceptance_criteria" | "priority"
            )
        }) {
            return Err(invalid());
        }
        let mut value = Object::from([
            (
                "id".into(),
                story
                    .get("id")
                    .cloned()
                    .unwrap_or_else(|| Value::String(format!("US-{}", index + 1))),
            ),
            (
                "title".into(),
                story
                    .get("title")
                    .cloned()
                    .unwrap_or_else(|| Value::String(String::new())),
            ),
            (
                "description".into(),
                story
                    .get("description")
                    .cloned()
                    .unwrap_or_else(|| Value::String(String::new())),
            ),
            (
                "acceptanceCriteria".into(),
                story
                    .get("acceptance_criteria")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(vec![])),
            ),
        ]);
        if let Some(priority) = story.get("priority") {
            value.insert("priority".into(), priority.clone());
        }
        normalized.push(Value::Object(value));
    }
    let mut body = Object::from([
        ("codebase_id".into(), workspace),
        (
            "prd".into(),
            Value::Object(Object::from([
                ("project".into(), project),
                ("branchName".into(), branch),
                (
                    "description".into(),
                    args.get("description")
                        .cloned()
                        .unwrap_or_else(|| Value::String(String::new())),
                ),
                ("userStories".into(), Value::Array(normalized)),
            ])),
        ),
    ]);
    for key in ["max_iterations", "model", "run_mode", "max_parallel"] {
        if let Some(v) = args.get(key) {
            body.insert(key.into(), v.clone());
        }
    }
    Ok(body)
}