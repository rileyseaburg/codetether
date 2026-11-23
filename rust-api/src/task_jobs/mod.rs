//! Finite task Job routing and admission. Runtime authorization and complete
//! Kubernetes listing are required before calling these pure policy functions.
use crate::json::{Object, Value};
use std::collections::BTreeSet;
pub mod manifest;

/// Operator-owned routing scope, never populated from task metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub tenant: String,
    pub repository: String,
    pub workspace: String,
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    LegacySession,
    MissingWorkKey,
    Capacity,
    Binding,
}
fn text<'a>(o: &'a Object, key: &str) -> Option<&'a str> {
    match o.get(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn object<'a>(o: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match o.get(key) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Invalid),
    }
}
pub fn route(
    metadata: &Object,
    workspace: &str,
    timeout: u64,
    repositories: &BTreeSet<String>,
) -> Result<Object, Error> {
    let mut result = metadata.clone();
    if text(metadata, "source") != Some("forgejo-webhook")
        || !text(metadata, "repo").is_some_and(|r| repositories.contains(r))
    {
        return Ok(result);
    }
    if metadata
        .get("preserve_session_workspace")
        .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)))
    {
        return Err(Error::LegacySession);
    }
    let key = text(metadata, "forgejo_work_key")
        .filter(|s| !s.is_empty() && s.len() <= 8192)
        .ok_or(Error::MissingWorkKey)?;
    if workspace.is_empty()
        || workspace.len() > 128
        || !workspace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        || timeout == 0
    {
        return Err(Error::Invalid);
    }
    let mut caps = BTreeSet::from(["task-job".to_owned()]);
    if let Some(value) = metadata
        .get("required_capabilities")
        .filter(|v| **v != Value::Null)
    {
        let Value::Array(values) = value else {
            return Err(Error::Invalid);
        };
        if values.len() > 128 {
            return Err(Error::Invalid);
        }
        for value in values {
            let Value::String(s) = value else {
                return Err(Error::Invalid);
            };
            if s.is_empty() || s.len() > 255 || s.chars().any(char::is_control) {
                return Err(Error::Invalid);
            }
            caps.insert(s.clone());
        }
    }
    let digest = crate::hash::sha256(key.as_bytes());
    let name = format!(
        "ct-task-{}",
        digest[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    result.remove("target_worker_id");
    result.remove("target_agent_name");
    for (key, value) in [
        ("job_execution", Value::Bool(true)),
        ("job_name", Value::String(name.clone())),
        (
            "job_readonly",
            Value::Bool(
                text(metadata, "workflow_stage") == Some("review_chunk")
                    && text(metadata, "agent_type") == Some("plan"),
            ),
        ),
        ("job_workspace_id", Value::String(workspace.into())),
        ("job_timeout", Value::from(timeout.min(7200))),
        ("target_agent_name", Value::String(name)),
        (
            "required_capabilities",
            Value::Array(caps.into_iter().map(Value::String).collect()),
        ),
    ] {
        result.insert(key.into(), value);
    }
    Ok(result)
}
pub struct Limits {
    pub coding: usize,
    pub readonly: usize,
    pub retained: usize,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Ready,
    Wait,
}
/// The input must be a complete list of managed Jobs, not one API page.
/// Unknown/malformed conditions cannot establish that a Job has terminated.
pub fn admit(
    jobs: &[Object],
    readonly: bool,
    workspace: &str,
    limits: &Limits,
) -> Result<Admission, Error> {
    if jobs.len() > 10000
        || workspace.is_empty()
        || limits.coding == 0
        || limits.readonly == 0
        || limits.retained == 0
    {
        return Err(Error::Invalid);
    }
    let mut retained = 0;
    let mut same_class = 0;
    let mut workspace_busy = false;
    let mut names = BTreeSet::new();
    for job in jobs {
        let meta = object(job, "metadata")?;
        if !names.insert(text(meta, "name").ok_or(Error::Invalid)?) {
            return Err(Error::Invalid);
        }
        let labels = object(meta, "labels")?;
        if text(labels, "codetether.io/task-job") != Some("true") {
            return Err(Error::Binding);
        }
        let is_readonly = text(labels, "codetether.io/job-class") == Some("readonly");
        if !is_readonly {
            retained += 1;
        }
        let terminal = match job.get("status") {
            None | Some(Value::Null) => false,
            Some(Value::Object(status)) => match status.get("conditions") {
                None | Some(Value::Null) => false,
                Some(Value::Array(conditions)) => {
                    let mut terminal = false;
                    for c in conditions {
                        let Value::Object(c) = c else {
                            return Err(Error::Invalid);
                        };
                        if matches!(text(c, "type"), Some("Complete" | "Failed"))
                            && text(c, "status") == Some("True")
                        {
                            terminal = true;
                        }
                    }
                    terminal
                }
                _ => return Err(Error::Invalid),
            },
            _ => return Err(Error::Invalid),
        };
        if !terminal {
            if is_readonly == readonly {
                same_class += 1;
            }
            if !readonly {
                let annotations = object(meta, "annotations")?;
                if text(annotations, "codetether.io/workspace-id") == Some(workspace) {
                    workspace_busy = true;
                }
            }
        }
    }
    if !readonly && retained >= limits.retained {
        return Err(Error::Capacity);
    }
    Ok(
        if workspace_busy
            || same_class
                >= if readonly {
                    limits.readonly
                } else {
                    limits.coding
                }
        {
            Admission::Wait
        } else {
            Admission::Ready
        },
    )
}

pub mod kubernetes;
pub mod terminal;
pub(crate) mod config;
