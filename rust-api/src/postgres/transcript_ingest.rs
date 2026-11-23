//! Authorized external transcript ingestion into durable conversation storage.
use super::{
    conversations::Database,
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    conversations::{access, message_write, session_details_http, session_write, worker_message},
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn route(path: &str) -> Option<session_details_http::Route> {
    session_details_http::route(path.strip_suffix("/ingest")?)
}
fn timestamp(value: &Value) -> Option<Timestamp> {
    let value = match value {
        Value::Number(n) => {
            let seconds = n.as_str().parse::<f64>().ok()?;
            if seconds > 1e11 {
                json::parse(&(seconds / 1000.0).to_string()).ok()?
            } else {
                value.clone()
            }
        }
        Value::String(s) => Value::String(s.trim().into()),
        _ => return None,
    };
    Timestamp::from_value(&value).ok()
}
fn normalize(
    request: &Request,
    id: &str,
    now: &Timestamp,
) -> Result<(String, Object, Vec<Object>), ()> {
    if request.target.contains('?') || request.body.len() > 1024 * 1024 {
        return Err(());
    }
    let Value::Object(body) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    let source: String = match body.get("source") {
        None | Some(Value::Null) => "external".into(),
        Some(Value::String(s)) if s.len() <= 1024 && !s.contains('\0') => {
            if s.trim().is_empty() {
                "external".into()
            } else {
                s.trim().into()
            }
        }
        _ => return Err(()),
    };
    let mut session = match body.get("session") {
        None | Some(Value::Null) => Object::new(),
        Some(Value::Object(s)) => s.clone(),
        _ => return Err(()),
    };
    session.insert("id".into(), Value::String(id.into()));
    for (key, alias) in [
        ("project_id", "projectID"),
        ("directory", "path"),
        ("created_at", "created"),
        ("updated_at", "updated"),
    ] {
        if session.get(key).is_none_or(|v| *v == Value::Null)
            && let Some(v) = session.get(alias).cloned()
        {
            session.insert(key.into(), v);
        }
    }
    for key in ["created_at", "updated_at"] {
        let time = session
            .get(key)
            .and_then(timestamp)
            .unwrap_or_else(|| now.clone());
        session.insert(key.into(), Value::String(time.isoformat()));
    }
    let mut summary = match session.remove("summary") {
        Some(Value::Object(s)) => s,
        _ => Object::new(),
    };
    if !summary.contains_key("source") {
        summary.insert("source".into(), Value::String(source.clone()));
    }
    match body.get("worker_id") {
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 512 => {
            if !summary.contains_key("worker_id") {
                summary.insert("worker_id".into(), Value::String(s.clone()));
            }
        }
        None | Some(Value::Null) => (),
        _ => return Err(()),
    }
    session.insert("summary".into(), Value::Object(summary));
    let messages = match body.get("messages") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(a)) if a.len() <= 4096 => a.as_slice(),
        _ => return Err(()),
    };
    let mut normalized = Vec::new();
    for message in messages {
        let Value::Object(raw) = message else {
            return Err(());
        };
        if let Some(Value::String(s)) = raw.get("session_id")
            && s != id
        {
            return Err(());
        }
        let mut raw = raw.clone();
        if !matches!(raw.get("id"),Some(Value::String(s)) if !s.is_empty()) {
            raw.insert(
                "id".into(),
                Value::String(crate::ids::Uuid::generate().map_err(|_| ())?.hyphenated()),
            );
        }
        if !matches!(raw.get("tokens"), Some(Value::Object(_))) {
            raw.insert("tokens".into(), Value::Object(Object::new()));
        }
        if !matches!(raw.get("tool_calls"), Some(Value::Array(_))) {
            let tools = raw
                .get("toolCalls")
                .filter(|v| matches!(v, Value::Array(_)))
                .cloned()
                .unwrap_or(Value::Array(vec![]));
            raw.insert("tool_calls".into(), tools);
        }
        let mut record = worker_message::record(&raw, id);
        let created = record
            .get("created_at")
            .and_then(timestamp)
            .unwrap_or_else(|| now.clone());
        record.insert("created_at".into(), Value::String(created.isoformat()));
        normalized.push(record);
    }
    Ok((source, session, normalized))
}
fn denied(error: access::Error) -> Response {
    failure(
        match error {
            access::Error::Unauthenticated => 401,
            access::Error::Forbidden => 403,
            access::Error::NotFound => 404,
            access::Error::Unavailable => 503,
        },
        "ingest_authorization_failed",
    )
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let Some(route) = route(request.path()) else {
        return failure(404, "not_found");
    };
    let mut db = match Database::from_config(services.database) {
        Ok(db) => db,
        Err(_) => return failure(503, "ingest_unavailable"),
    };
    let workspace = match access::authorize_workspace(
        &route.workspace,
        identity,
        &db,
        services.opa,
        services.roles,
    ) {
        Ok(v) => v,
        Err(e) => return denied(e),
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let (source, session, messages) = match normalize(request, &route.session, now) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_transcript"),
    };
    let plan = match session_write::prepare(&workspace, &session, now) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_session"),
    };
    if let Err(error) = plan.commit(&mut db) {
        return persistence(error, 0);
    }
    let bound = match workspace.bind_session(&route.session, &db) {
        Ok(v) => v,
        Err(e) => return denied(e),
    };
    for (count, message) in messages.iter().enumerate() {
        let plan = match message_write::prepare(&bound, message, now) {
            Ok(v) => v,
            Err(_) => return failure(422, "invalid_message"),
        };
        if let Err(error) = plan.commit(&mut db, || Ok::<_, ()>(())) {
            return persistence(error, count);
        }
    }
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("success".into(), Value::Bool(true)),
            ("session_id".into(), Value::String(route.session)),
            ("source".into(), Value::String(source)),
            (
                "messages_ingested".into(),
                Value::from(messages.len() as u64),
            ),
        ])),
    ))
}
fn persistence(error: message_write::CommitError, count: usize) -> Response {
    no_store(Response::json(
        if error == message_write::CommitError::Denied {
            403
        } else {
            503
        },
        &Value::Object(Object::from([
            ("success".into(), Value::Bool(false)),
            (
                "error".into(),
                Value::String("ingest_persistence_failed".into()),
            ),
            ("messages_ingested".into(), Value::from(count as u64)),
            (
                "outcome_unknown".into(),
                Value::Bool(error == message_write::CommitError::OutcomeUnknown),
            ),
        ])),
    ))
}
