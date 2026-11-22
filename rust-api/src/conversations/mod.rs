//! Workspace conversation continuity, distinct from OAuth login sessions.
pub mod access;
pub mod agent_process;
pub mod active_session;
pub mod history;
pub mod history_http;
pub mod history_reader;
pub mod local_agent;
pub mod local_files;
pub mod memory;
pub mod message_read;
pub mod message_write;
pub mod records;
pub mod resume_local;
pub mod resume_local_http;
pub mod resume_notify;
pub mod resume_prompt;
pub mod resume_remote;
pub mod resume_remote_http;
pub mod resume_request;
pub mod resume_target;
pub mod resume_task;
pub mod session_cache;
pub mod session_details;
pub mod session_details_http;
pub mod session_listing;
pub mod session_listing_http;
pub mod session_memory;
pub mod session_merge;
pub mod session_page;
pub mod session_read;
pub mod session_sync;
pub mod session_sync_http;
pub mod session_write;
pub mod transcript;
pub mod worker_message;
pub mod worker_sync;
pub mod worker_sync_http;
use crate::{
    dispatch::Prepared,
    json::{Object, Value},
    routing::{self, Config, Request},
    timestamp::Timestamp,
};

pub struct Resume<'a> {
    pub workspace_id: &'a str,
    pub session_id: &'a str,
    pub prompt: Option<&'a str>,
    pub agent: &'a str,
    pub model: Option<&'a str>,
    pub model_ref: Option<&'a str>,
    pub worker_personality: Option<&'a str>,
}
pub struct MessageIds<'a> {
    pub message: &'a str,
    pub part: &'a str,
}
pub struct UserMessage {
    pub database: Value,
    pub cache: Value,
}
pub struct ResumePlan {
    pub task: Prepared,
    pub user_message: Option<UserMessage>,
    pub local_payload: Option<Value>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    MissingIdentifier,
    Routing(routing::Error),
}
/// Prepares data only. Callers must authorize workspace/session ownership before
/// reading history or committing the message/task. Success is not a queued task.
pub fn prepare_resume(
    config: &Config,
    request: Resume<'_>,
    ids: Option<MessageIds<'_>>,
    now: &Timestamp,
) -> Result<ResumePlan, Error> {
    if request.workspace_id.is_empty() || request.session_id.is_empty() {
        return Err(Error::MissingIdentifier);
    }
    let supplied = request.prompt.filter(|s| !s.is_empty());
    let prompt = supplied.unwrap_or("Continue where we left off");
    let mut metadata = Object::from([("resume_session_id".into(), text(request.session_id))]);
    for (key, value) in [("model", request.model), ("model_ref", request.model_ref)] {
        if let Some(value) = value.filter(|s| !s.is_empty()) {
            metadata.insert(key.into(), text(value));
        }
    }
    let (routing, metadata) = config
        .select(Request {
            prompt,
            agent_type: request.agent,
            file_count: 0,
            metadata: &metadata,
            model: request.model,
            model_ref: request.model_ref,
            target_agent: None,
            personality: request.worker_personality,
        })
        .map_err(Error::Routing)?;
    let model = metadata
        .get("model")
        .filter(|v| truthy(v))
        .cloned()
        .or_else(|| request.model.map(text))
        .unwrap_or(Value::Null);
    let title = format!(
        "Resume session: {}",
        supplied
            .map(|p| p.chars().take(50).collect::<String>())
            .unwrap_or("Continue".into())
    );
    let arguments = Object::from([
        ("codebase_id".into(), text(request.workspace_id)),
        ("title".into(), text(&title)),
        ("prompt".into(), text(prompt)),
        ("agent_type".into(), text(request.agent)),
        ("model".into(), model.clone()),
        ("metadata".into(), Value::Object(metadata)),
        (
            "model_ref".into(),
            routing
                .model_ref
                .as_deref()
                .map(text)
                .unwrap_or(Value::Null),
        ),
    ]);
    let mut local_payload = None;
    let user_message = if let Some(prompt) = supplied {
        let ids = ids
            .filter(|ids| !ids.message.is_empty() && !ids.part.is_empty())
            .ok_or(Error::MissingIdentifier)?;
        let created = now.isoformat();
        let time = || object([("created", text(&created))]);
        let cache = object([
            ("id", text(ids.message)),
            ("sessionID", text(request.session_id)),
            ("role", text("user")),
            ("time", time()),
            (
                "info",
                object([
                    ("id", text(ids.message)),
                    ("sessionID", text(request.session_id)),
                    ("role", text("user")),
                    ("content", text(prompt)),
                    ("time", time()),
                ]),
            ),
            (
                "parts",
                Value::Array(vec![object([
                    ("id", text(ids.part)),
                    ("sessionID", text(request.session_id)),
                    ("messageID", text(ids.message)),
                    ("type", text("text")),
                    ("text", text(prompt)),
                ])]),
            ),
        ]);
        let database = object([
            ("id", text(ids.message)),
            ("session_id", text(request.session_id)),
            ("role", text("user")),
            ("content", text(prompt)),
            ("model", Value::Null),
            ("created_at", text(&created)),
        ]);
        let mut local = Object::from([
            ("content".into(), text(prompt)),
            ("agent".into(), text(request.agent)),
        ]);
        if truthy(&model) {
            local.insert("model".into(), model);
        }
        local_payload = Some(Value::Object(local));
        Some(UserMessage { database, cache })
    } else {
        None
    };
    Ok(ResumePlan {
        task: Prepared { arguments, routing },
        user_message,
        local_payload,
    })
}
fn text(s: &str) -> Value {
    Value::String(s.into())
}
fn object<const N: usize>(items: [(&str, Value); N]) -> Value {
    Value::Object(items.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_str().parse::<f64>().is_ok_and(|n| n != 0.0),
    }
}
