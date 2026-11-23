//! Queue tools share the native authorization and durable read paths.
use super::loop_http::Services;
use crate::{
    http::Request,
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
};

pub fn definitions() -> Vec<Value> {
    let Value::Array(definitions) = json::parse(r#"[
      {"name":"get_queue_stats","description":"Read global queue statistics. Requires administrator access.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}},
      {"name":"list_task_runs","description":"List your task runs in your tenant, newest first.","inputSchema":{"type":"object","properties":{"user_id":{"type":"string","description":"If supplied, must match your authenticated user ID."},"status":{"type":"string","enum":["queued","running","needs_input","completed","failed","cancelled"]},"limit":{"type":"integer","minimum":1,"maximum":100,"default":100}},"additionalProperties":false}}
    ]"#).expect("static queue tool schemas") else { unreachable!() };
    definitions
}

pub fn invoke(
    name: &str,
    args: &Object,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Result<Object, HandlerError> {
    let stats = name == "get_queue_stats";
    let mut user = None;
    let target = if stats {
        if !args.is_empty() {
            return Err(HandlerError::InvalidParams);
        }
        super::queue_admin::PATH.to_owned()
    } else {
        if args
            .keys()
            .any(|k| !matches!(k.as_str(), "user_id" | "status" | "limit"))
        {
            return Err(HandlerError::InvalidParams);
        }
        let (_, authenticated) = super::queue_runs::authorize(identity, &services, "tasks:read")
            .map_err(|r| status_error(r.status))?;
        if let Some(requested) = args.get("user_id")
            && requested != &Value::String(authenticated.clone())
        {
            return Err(HandlerError::Forbidden);
        }
        user = Some(authenticated);
        let limit = match args.get("limit") {
            None => 100,
            Some(Value::Number(value)) => value
                .as_str()
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .ok_or(HandlerError::InvalidParams)?,
            _ => return Err(HandlerError::InvalidParams),
        };
        let mut target = format!("/v1/queue/runs?limit={limit}");
        if let Some(status) = args.get("status") {
            let Value::String(status) = status else {
                return Err(HandlerError::InvalidParams);
            };
            if !matches!(
                status.as_str(),
                "queued" | "running" | "needs_input" | "completed" | "failed" | "cancelled"
            ) {
                return Err(HandlerError::InvalidParams);
            }
            target.push_str("&status=");
            target.push_str(status);
        }
        target
    };
    let request = Request {
        method: "GET".into(),
        target,
        headers: vec![],
        trailers: vec![],
        body: vec![],
    };
    let response = if stats {
        super::queue_admin::handle(&request, identity, services)
    } else {
        super::queue_runs::handle(&request, identity, services)
    };
    if matches!(response.status, 401 | 403 | 500..=599) {
        return Err(status_error(response.status));
    }
    let mut body =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| HandlerError::Unavailable)?)
            .map_err(|_| HandlerError::Unavailable)?;
    if response.status == 200 {
        let Value::Object(mut object) = body else {
            return Err(HandlerError::Unavailable);
        };
        if stats {
            let Some(Value::Object(mut queue)) = object.remove("queue") else {
                return Err(HandlerError::Unavailable);
            };
            let mut projected = Object::new();
            for field in [
                "queued",
                "running",
                "completed_24h",
                "failed_24h",
                "avg_runtime_seconds",
                "avg_wait_seconds",
                "users_with_running_tasks",
            ] {
                projected.insert(
                    field.into(),
                    queue.remove(field).ok_or(HandlerError::Unavailable)?,
                );
            }
            object = Object::from([("stats".into(), Value::Object(projected))]);
        } else {
            let Some(Value::Array(runs)) = object.remove("runs") else {
                return Err(HandlerError::Unavailable);
            };
            let mut projected = Vec::new();
            for run in runs {
                let Value::Object(mut run) = run else {
                    return Err(HandlerError::Unavailable);
                };
                run.remove("notify_email");
                run.insert(
                    "user_id".into(),
                    Value::String(user.clone().ok_or(HandlerError::Unavailable)?),
                );
                projected.push(Value::Object(run));
            }
            object.insert("runs".into(), Value::Array(projected));
        }
        object.insert("success".into(), Value::Bool(true));
        body = Value::Object(object);
    }
    let text = json::encode(&body);
    if text.len() > 900000 {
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
                ("text".into(), Value::String(text)),
            ]))]),
        ),
    ]))
}
fn status_error(status: u16) -> HandlerError {
    match status {
        401 => HandlerError::Unauthorized,
        403 => HandlerError::Forbidden,
        _ => HandlerError::Unavailable,
    }
}
