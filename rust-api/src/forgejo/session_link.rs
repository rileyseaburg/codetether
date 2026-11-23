//! Stable terminal-comment transcript links, compatible with Python signatures.
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
fn origin(value: &str) -> bool {
    value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .is_some_and(crate::object_storage::authority)
}
fn native_url(value: &str) -> bool {
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let Some((authority, path)) = rest.split_once('/') else {
        return false;
    };
    origin(&format!(
        "{}://{authority}",
        value.split_once("://").unwrap().0
    )) && !path.is_empty()
        && value.len() <= 4096
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-_.~%".contains(&b))
}
fn segment(value: &str) -> String {
    let mut output = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            output.push(b as char)
        } else {
            output.push_str(&format!("%{b:02X}"))
        }
    }
    output
}
pub fn task_link(
    task: &Object,
    public_origin: Option<&str>,
    secret: Option<&str>,
    ttl: i64,
) -> Option<String> {
    if let Some(Value::Object(metadata)) = task.get("metadata")
        && let Some(Value::String(url)) = metadata.get("forgejo_agent_task_url")
        && native_url(url)
    {
        return Some(url.clone());
    }
    let public_origin = public_origin?.trim_end_matches('/');
    let secret = secret.filter(|s| !s.is_empty())?;
    if !origin(public_origin) || ttl <= 0 {
        return None;
    }
    let Value::String(task_id) = task.get("id")? else {
        return None;
    };
    if task_id.is_empty() || task_id.len() > 1024 || task_id.chars().any(char::is_control) {
        return None;
    }
    // A retry must render the same journaled body, not issue a fresh expiration.
    let time = task
        .get("completed_at")
        .filter(|v| **v != Value::Null)
        .or_else(|| task.get("created_at"))?;
    let timestamp = Timestamp::from_value(time).ok()?;
    let epoch = Timestamp::from_epoch_seconds(0.0).ok()?;
    let seconds = i64::try_from(timestamp.elapsed_utc_micros(&epoch).div_euclid(1_000_000)).ok()?;
    let expires = seconds.checked_add(ttl)?;
    let signature = crate::postgres::session_view::signature(task_id, expires, secret);
    Some(format!(
        "{public_origin}/sessions/tasks/{}?expires={expires}&signature={signature}",
        segment(task_id)
    ))
}
pub fn from_env(task: &Object) -> Option<String> {
    let origin = std::env::var("CODETETHER_PUBLIC_URL").ok();
    let secret = std::env::var("CODETETHER_SESSION_VIEW_SECRET")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("FORGEJO_WEBHOOK_SECRET").ok());
    let ttl = std::env::var("CODETETHER_SESSION_VIEW_TTL_SECONDS")
        .ok()
        .map_or(Some(604800), |s| s.parse().ok())
        .unwrap_or(0);
    task_link(task, origin.as_deref(), secret.as_deref(), ttl)
}
