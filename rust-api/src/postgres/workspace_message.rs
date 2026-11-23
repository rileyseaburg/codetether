//! Resolve the current owned session and use the shared resume implementation.
use super::{
    Transaction,
    conversation_http::ResumeEndpoint,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    usage::Config,
};
use crate::{
    conversations::access,
    http::{Header, Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/workspaces/")?
            .strip_suffix("/message")?,
    )
}
fn body(request: &Request) -> Result<Object, u16> {
    if request.target.contains('?') {
        return Err(422);
    }
    if request.body.len() > 1024 * 1024 {
        return Err(413);
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return Err(415);
    }
    let Value::Object(mut v) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| 422_u16)?)
            .map_err(|_| 422_u16)?
    else {
        return Err(422);
    };
    if v.keys().any(|k| !matches!(k.as_str(), "message" | "agent")) {
        return Err(422);
    }
    let Some(Value::String(message)) = v.remove("message") else {
        return Err(422);
    };
    if message.trim().is_empty() || message.len() > 512 * 1024 || message.contains('\0') {
        return Err(422);
    }
    let agent = match v.remove("agent") {
        None | Some(Value::Null) => "build".into(),
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control) =>
        {
            s
        }
        _ => return Err(422),
    };
    Ok(Object::from([
        ("prompt".into(), Value::String(message)),
        ("agent".into(), Value::String(agent)),
    ]))
}
pub fn handle<I: IdentityVerifier>(
    request: &Request,
    endpoint: &mut ResumeEndpoint<'_, I>,
    database: &Config,
    now: &Timestamp,
) -> Response {
    let Some(id) = route(request.path()) else {
        return failure(404, "not_found");
    };
    let workspace = match access::authorize_workspace(
        &id,
        endpoint.identity,
        endpoint.reads,
        endpoint.opa,
        endpoint.roles,
    ) {
        Ok(w) if w.may_write() => w,
        _ => return failure(403, "workspace_forbidden"),
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let body = match body(request) {
        Ok(v) => v,
        Err(status) => return failure(status, "invalid_workspace_message"),
    };
    let selected = (|| {
        let mut c = database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let row = one(
            &mut c,
            "SELECT jsonb_build_object('session_id',s.id) FROM workspaces w JOIN sessions s ON s.id=w.session_id AND s.workspace_id=w.id WHERE w.id=$1 AND w.tenant_id=$2 AND w.path=$3 AND (s.tenant_id=$2 OR s.tenant_id IS NULL)",
            &[
                Some(&id),
                Some(workspace.tenant_id()),
                Some(workspace.path()),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(row)
    })();
    let session = match selected {
        Ok(Some(row)) => match row.get("session_id") {
            Some(Value::String(id)) => id.clone(),
            _ => return failure(503, "session_unavailable"),
        },
        Ok(None) => return failure(409, "no_active_session"),
        Err(_) => return failure(503, "session_unavailable"),
    };
    let forwarded = Request {
        method: "POST".into(),
        target: format!(
            "/v1/agent/workspaces/{}/sessions/{}/resume",
            component(&id),
            component(&session)
        ),
        headers: vec![Header {
            name: "content-type".into(),
            value: b"application/json".to_vec(),
        }],
        body: json::encode(&Value::Object(body)).into_bytes(),
        trailers: vec![],
    };
    if let Some(r) = super::finops_guard::handle(&forwarded, endpoint.identity, database, now) {
        return r;
    }
    let mut result = endpoint
        .handle(&forwarded, now)
        .unwrap_or_else(|| failure(503, "resume_unavailable"));
    if (200..300).contains(&result.status)
        && let Ok(Value::Object(mut body)) = std::str::from_utf8(&result.body)
            .map_err(|_| ())
            .and_then(|v| json::parse(v).map_err(|_| ()))
    {
        body.insert("codebase_id".into(), Value::String(id.clone()));
        body.insert("workspace_id".into(), Value::String(id));
        result.body = json::encode(&Value::Object(body)).into_bytes();
    }
    no_store(result)
}
fn component(value: &str) -> String {
    let mut result = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            result.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(result, "%{b:02X}");
        }
    }
    result
}
