//! Legacy workspace tool names over tenant-scoped native workspace reads.
use super::conversation_runtime::Runtime;
use crate::{
    http::Request,
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn definitions() -> Vec<Value> {
    let Value::Array(v)=json::parse(r#"[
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
        method: "GET".into(),
        target,
        headers: vec![],
        trailers: vec![],
        body: vec![],
    };
    let response = super::workspace_http::handle(
        &request,
        identity,
        &runtime.database,
        &runtime.opa,
        &runtime.roles,
        now,
    )
    .ok_or(HandlerError::Unavailable)?;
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
    let encoded = json::encode(&body);
    if encoded.len() > 900000 {
        return Err(HandlerError::Unavailable);
    }
    Ok(Object::from([
        ("resultType".into(), Value::String("complete".into())),
        ("isError".into(), Value::Bool(response.status != 200)),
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
