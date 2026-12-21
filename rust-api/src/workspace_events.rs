//! UI event projection for workspace streams. No identity or transport authority
//! is inferred here: stream callers must authorize before delivering each frame.
pub(crate) mod actions;
use crate::{
    http::events::{Event, EventError},
    json::{self, Object, Value},
};

fn text(value: &str) -> Value {
    Value::String(value.into())
}
fn copy(out: &mut Object, source: &Object, fields: &[(&str, &str)]) {
    for (target, key) in fields {
        out.insert(
            (*target).into(),
            source.get(*key).cloned().unwrap_or(Value::Null),
        );
    }
}
fn object<'a>(source: &'a Object, key: &str, empty: &'a Object) -> &'a Object {
    match source.get(key) {
        Some(Value::Object(value)) => value,
        _ => empty,
    }
}
fn string<'a>(source: &'a Object, key: &str, default: &'a str) -> &'a str {
    match source.get(key) {
        Some(Value::String(value)) => value,
        _ => default,
    }
}
fn frame(name: &str, out: Object) -> Result<Event, EventError> {
    Event::json_with_limit(Some(name), None, &Value::Object(out), 2 * 1024 * 1024)
}

/// Project an agent `/event` payload into the existing dashboard contract.
pub fn agent(event: &Object, workspace: &str) -> Result<Event, EventError> {
    agent_frame(event, workspace, None)
}

/// Only the durable reader can associate an agent event with a task.
/// The local agent proxy must never infer one from session or payload fields.
pub(crate) fn agent_frame(
    event: &Object,
    workspace: &str,
    task: Option<(&str, &Object)>,
) -> Result<Event, EventError> {
    let empty = Object::new();
    let kind = string(event, "type", "");
    let properties = object(event, "properties", &empty);
    let mut out = Object::from([("workspace_id".into(), text(workspace))]);
    let name: String = match kind {
        "message.updated" => {
            let info = object(properties, "info", &empty);
            copy(
                &mut out,
                info,
                &[
                    ("message_id", "id"),
                    ("session_id", "sessionID"),
                    ("role", "role"),
                    ("model", "model"),
                    ("agent", "agent"),
                    ("cost", "cost"),
                    ("tokens", "tokens"),
                ],
            );
            out.insert(
                "time".into(),
                info.get("time")
                    .cloned()
                    .unwrap_or(Value::Object(Object::new())),
            );
            "message".into()
        }
        "message.part.updated" => {
            let part = object(properties, "part", &empty);
            let part_type = string(part, "type", "None");
            copy(
                &mut out,
                part,
                &[
                    ("part_id", "id"),
                    ("message_id", "messageID"),
                    ("session_id", "sessionID"),
                    ("part_type", "type"),
                ],
            );
            match part_type {
                "text" | "reasoning" => {
                    out.insert("text".into(), part.get("text").cloned().unwrap_or(text("")));
                    copy(&mut out, properties, &[("delta", "delta")]);
                }
                "tool" => {
                    copy(
                        &mut out,
                        part,
                        &[("tool_name", "tool"), ("call_id", "callID")],
                    );
                    copy(
                        &mut out,
                        object(part, "state", &empty),
                        &[
                            ("status", "status"),
                            ("input", "input"),
                            ("output", "output"),
                            ("title", "title"),
                            ("error", "error"),
                            ("metadata", "metadata"),
                            ("time", "time"),
                        ],
                    );
                }
                "step-start" => copy(&mut out, part, &[("snapshot", "snapshot")]),
                "step-finish" => copy(
                    &mut out,
                    part,
                    &[("reason", "reason"), ("cost", "cost"), ("tokens", "tokens")],
                ),
                "file" => copy(
                    &mut out,
                    part,
                    &[("filename", "filename"), ("url", "url"), ("mime", "mime")],
                ),
                "agent" => copy(&mut out, part, &[("agent_name", "name")]),
                _ => (),
            }
            format!("part.{part_type}")
        }
        "session.status" => {
            copy(
                &mut out,
                properties,
                &[
                    ("session_id", "sessionID"),
                    ("status", "status"),
                    ("agent", "agent"),
                ],
            );
            "status".into()
        }
        "session.idle" => {
            copy(&mut out, properties, &[("session_id", "sessionID")]);
            "idle".into()
        }
        "rlm.routing.decision" => {
            copy(
                &mut out,
                properties,
                &[
                    ("session_id", "sessionID"),
                    ("tool", "tool"),
                    ("call_id", "callID"),
                    ("decision", "decision"),
                    ("reason", "reason"),
                    ("estimated_tokens", "estimatedTokens"),
                    ("context_limit", "contextLimit"),
                    ("threshold", "threshold"),
                    ("mode", "mode"),
                ],
            );
            "rlm.routing".into()
        }
        "file.edited" => {
            copy(&mut out, properties, &[("path", "path"), ("hash", "hash")]);
            "file_edit".into()
        }
        "command.executed" => {
            copy(
                &mut out,
                properties,
                &[
                    ("command", "command"),
                    ("exit_code", "exitCode"),
                    ("output", "output"),
                ],
            );
            "command".into()
        }
        "lsp.diagnostics" => {
            copy(
                &mut out,
                properties,
                &[("path", "path"), ("diagnostics", "diagnostics")],
            );
            "diagnostics".into()
        }
        "todo.updated" => {
            copy(&mut out, properties, &[("todos", "info")]);
            "todo".into()
        }
        _ => {
            out.insert("raw".into(), Value::Object(event.clone()));
            kind.replace('.', "_")
        }
    };
    out.insert("event_type".into(), text(&name));
    if let Some((id, chunk)) = task {
        out.insert("task_id".into(), text(id));
        bind_action(&mut out, chunk);
    }
    frame(&name, out)
}

/// Project one worker output line. Trusted routing fields always replace any
/// worker-supplied IDs. Invalid JSON beginning with `{` is skipped as before.
pub fn output(
    line: &str,
    task: &str,
    worker: Option<&str>,
    session: Option<&str>,
) -> Result<Option<Event>, EventError> {
    output_frame(line, task, worker, session, None)
}

pub(crate) fn output_frame(
    line: &str,
    task: &str,
    worker: Option<&str>,
    session: Option<&str>,
    workspace: Option<(&str, &Object)>,
) -> Result<Option<Event>, EventError> {
    if line.len() > 2 * 1024 * 1024 {
        return Err(EventError::TooLarge);
    }
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let empty = Object::new();
    let mut out = Object::from([
        ("task_id".into(), text(task)),
        ("worker_id".into(), worker.map_or(Value::Null, text)),
        ("session_id".into(), session.map_or(Value::Null, text)),
    ]);
    let name: String;
    match json::parse(line) {
        Ok(Value::Object(event)) => {
            let kind = string(&event, "type", "message");
            let part = object(&event, "part", &empty);
            name = match kind {
                "text" => {
                    let content = string(part, "text", "");
                    if content.is_empty() {
                        return Ok(None);
                    }
                    out.insert("type".into(), text("text"));
                    out.insert("content".into(), text(content));
                    "message".into()
                }
                "step_start" | "step_finish" => {
                    out.insert("type".into(), text(kind));
                    "status".into()
                }
                "tool_use" => {
                    out.insert("type".into(), text(kind));
                    copy(&mut out, part, &[("tool", "tool"), ("state", "state")]);
                    "tool".into()
                }
                _ => {
                    let name = kind.to_owned();
                    let mut merged = event;
                    for (key, value) in out.iter() {
                        merged.insert(key.clone(), value.clone());
                    }
                    out = merged;
                    name
                }
            };
        }
        Ok(_) => return Err(EventError::InvalidField),
        Err(_) if line.starts_with('{') => return Ok(None),
        Err(_) => {
            name = "message".into();
            out.insert("type".into(), text("text"));
            out.insert("content".into(), text(line));
        }
    }
    if let Some((id, chunk)) = workspace {
        out.insert("workspace_id".into(), text(id));
        bind_action(&mut out, chunk);
    }
    frame(&name, out).map(Some)
}

fn bind_action(out: &mut Object, chunk: &Object) {
    out.remove("action_id");
    out.remove("output_cursor");
    if let Some(cursor) = chunk.get("cursor") {
        out.insert("output_cursor".into(), cursor.clone());
    }
    if let [summary] = actions::project(chunk).as_slice() {
        out.insert("action_id".into(), summary["action_id"].clone());
    }
}
