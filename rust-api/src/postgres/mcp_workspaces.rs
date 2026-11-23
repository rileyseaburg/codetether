//! Legacy workspace tool names over tenant-scoped native workspace reads.
use super::conversation_runtime::Runtime;
use crate::{
    http::{Header, Request, Response},
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn definitions() -> Vec<Value> {
    let Value::Array(v)=json::parse(r#"[
 {"name":"delete_codebase","description":"Remove a quiescent workspace registration and its stored tasks, runs, sessions, and messages. Owned local agents are stopped. Returns an error while active work or remote runtime cleanup remains. Does not delete source files.","inputSchema":{"type":"object","properties":{"codebase_id":{"type":"string","minLength":1,"maxLength":512}},"required":["codebase_id"],"additionalProperties":false}},
 {"name":"create_codebase","description":"Request workspace registration. An active worker validates the remote path before activation; optional worker_id selects that worker.","inputSchema":{"type":"object","properties":{"name":{"type":"string","minLength":1,"maxLength":255},"path":{"type":"string","minLength":1,"maxLength":4096},"description":{"type":"string"},"worker_id":{"type":"string","minLength":1,"maxLength":512}},"required":["name","path"],"additionalProperties":false}},
 {"name":"list_codebases","description":"List all registered workspaces in your tenant.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}},
 {"name":"get_codebase","description":"Read a registered workspace in your tenant.","inputSchema":{"type":"object","properties":{"codebase_id":{"type":"string","minLength":1,"maxLength":512}},"required":["codebase_id"],"additionalProperties":false}}
]"#).expect("static schemas")else{unreachable!()};
    v
}
pub fn invoke<A>(
    name: &str,
    args: &Object,
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Result<Object, HandlerError> {
    if name == "create_codebase" {
        return create(args, runtime, identity, now);
    }
    let listing = name == "list_codebases";
    let target = if listing {
        if !args.is_empty() {
            return Err(HandlerError::InvalidParams);
        }
        "/v1/agent/workspaces/list?include_duplicates=true".into()
    } else {
        let Some(Value::String(id)) = args.get("codebase_id") else {
            return Err(HandlerError::InvalidParams);
        };
        if args.len() != 1 {
            return Err(HandlerError::InvalidParams);
        }
        let encoded = if id == "list" {
            "%6cist".into()
        } else {
            super::mcp_ralph::encode_id(id)?
        };
        format!("/v1/agent/workspaces/{encoded}")
    };
    let request = Request {
        method: if name == "delete_codebase" {
            "DELETE"
        } else {
            "GET"
        }
        .into(),
        target,
        headers: vec![],
        trailers: vec![],
        body: vec![],
    };
    let response = if name == "delete_codebase" {
        super::workspace_remove_http::handle(
            &request,
            identity,
            super::loop_http::Services {
                database: &runtime.database,
                opa: &runtime.opa,
                roles: &runtime.roles,
            },
            runtime.local_runtime.as_ref(),
        )
    } else {
        super::workspace_http::handle(
            &request,
            identity,
            &runtime.database,
            &runtime.opa,
            &runtime.roles,
            now,
        )
        .ok_or(HandlerError::Unavailable)?
    };
    if name == "delete_codebase" {
        match response.status {
            401 => return Err(HandlerError::Unauthorized),
            403 => return Err(HandlerError::Forbidden),
            422 => return Err(HandlerError::InvalidParams),
            _ => (),
        }
        let mut body = json::parse(
            std::str::from_utf8(&response.body).map_err(|_| HandlerError::Unavailable)?,
        )
        .map_err(|_| HandlerError::Unavailable)?;
        if let Value::Object(ref mut object) = body {
            object.insert("codebase_id".into(), args["codebase_id"].clone());
        }
        return output(response, body);
    }
    match response.status {
        401 => return Err(HandlerError::Unauthorized),
        403 => return Err(HandlerError::Forbidden),
        500..=599 => return Err(HandlerError::Unavailable),
        _ => (),
    }
    let mut body =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| HandlerError::Unavailable)?)
            .map_err(|_| HandlerError::Unavailable)?;
    if response.status == 200 {
        body = if listing {
            let Value::Array(rows) = body else {
                return Err(HandlerError::Unavailable);
            };
            let rows = rows
                .into_iter()
                .map(|row| project(row, false))
                .collect::<Result<Vec<_>, _>>()?;
            Value::Object(Object::from([
                ("count".into(), Value::from(rows.len() as u64)),
                ("codebases".into(), Value::Array(rows)),
            ]))
        } else {
            project(body, true)?
        };
    }
    output(response, body)
}
fn output(response: Response, body: Value) -> Result<Object, HandlerError> {
    let encoded = json::encode(&body);
    if encoded.len() > 900000 {
        return Err(HandlerError::Unavailable);
    }
    Ok(Object::from([
        ("resultType".into(), Value::String("complete".into())),
        (
            "isError".into(),
            Value::Bool(!(200..300).contains(&response.status)),
        ),
        ("structuredContent".into(), body),
        (
            "content".into(),
            Value::Array(vec![Value::Object(Object::from([
                ("type".into(), Value::String("text".into())),
                ("text".into(), Value::String(encoded)),
            ]))]),
        ),
    ]))
}
fn project(row: Value, detail: bool) -> Result<Value, HandlerError> {
    let Value::Object(mut row) = row else {
        return Err(HandlerError::Unavailable);
    };
    let Some(Value::String(id)) = row.remove("id") else {
        return Err(HandlerError::Unavailable);
    };
    let mut projected = Object::from([("codebase_id".into(), Value::String(id))]);
    for field in ["name", "path", "worker_id", "status", "description"] {
        projected.insert(field.into(), row.remove(field).unwrap_or(Value::Null));
    }
    if detail {
        projected.insert(
            "created_at".into(),
            row.remove("created_at").unwrap_or(Value::Null),
        );
    }
    Ok(Value::Object(projected))
}

fn create<A>(
    args: &Object,
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Result<Object, HandlerError> {
    if args
        .keys()
        .any(|k| !matches!(k.as_str(), "name" | "path" | "description" | "worker_id"))
    {
        return Err(HandlerError::InvalidParams);
    }
    let request = Request {
        method: "POST".into(),
        target: "/v1/agent/workspaces".into(),
        headers: vec![Header {
            name: "content-type".into(),
            value: b"application/json".to_vec(),
        }],
        trailers: vec![],
        body: json::encode(&Value::Object(args.clone())).into_bytes(),
    };
    let response = super::workspace_request::handle(
        &request,
        identity,
        super::execution_create_http::Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
            routing: &runtime.routing,
            publisher: |task: &crate::execution::AgentTask| {
                runtime.execution_publisher.publish(task)
            },
            workers: &runtime.workers,
        },
        now,
    );
    match response.status {
        401 => return Err(HandlerError::Unauthorized),
        403 => return Err(HandlerError::Forbidden),
        422 => return Err(HandlerError::InvalidParams),
        _ => (),
    }
    let mut body =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| HandlerError::Unavailable)?)
            .map_err(|_| HandlerError::Unavailable)?;
    if response.status == 202
        && let Value::Object(ref mut body) = body
    {
        body.insert("message".into(), Value::String("Registration queued. The selected worker will validate the path before activation.".into()));
        for (header, field) in [
            ("X-CodeTether-Publication-Errors", "publication_errors"),
            ("X-CodeTether-Notification-Errors", "notification_errors"),
        ] {
            if let Some((_, value)) = response
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(header))
            {
                body.insert(field.into(), Value::String(value.clone()));
            }
        }
    }
    output(response, body)
}
