//! Terminal evidence and cleanup decisions. Callers supply a complete, owned
//! Pod list, persist this evidence, and recheck authorization before any patch.
use super::{Error, object, text};
use crate::json::{self, Object, Value};
#[derive(Debug, PartialEq)]
pub struct Observation {
    pub evidence: Vec<Value>,
    pub pods_absent: bool,
    pub cleanup: bool,
    pub failure: Option<String>,
}
fn array<'a>(o: &'a Object, key: &str) -> Result<&'a [Value], Error> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) => Ok(a),
        _ => Err(Error::Invalid),
    }
}
fn as_object(value: &Value) -> Result<&Object, Error> {
    match value {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Invalid),
    }
}
fn optional_object<'a>(o: &'a Object, key: &str) -> Result<Option<&'a Object>, Error> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(o)) => Ok(Some(o)),
        _ => Err(Error::Invalid),
    }
}
pub fn observe(
    task: &Object,
    job: &Object,
    pods: &[Object],
    mut remote_audit: impl FnMut(&Object) -> Result<bool, Error>,
) -> Result<Option<Observation>, Error> {
    let Some(status) = optional_object(job, "status")? else {
        return Ok(None);
    };
    let mut done = false;
    for condition in array(status, "conditions")? {
        let condition = as_object(condition)?;
        done |= matches!(text(condition, "type"), Some("Complete" | "Failed"))
            && text(condition, "status") == Some("True");
    }
    if !done {
        return Ok(None);
    }
    if pods.len() > 10000 {
        return Err(Error::Invalid);
    }
    let mut evidence = Vec::new();
    let mut failed_before_worker = !pods.is_empty();
    for pod in pods {
        let name = text(object(pod, "metadata")?, "name").ok_or(Error::Invalid)?;
        let mut init_failed = false;
        let mut worker_waiting = false;
        if let Some(status) = optional_object(pod, "status")? {
            for key in ["initContainerStatuses", "containerStatuses"] {
                for container in array(status, key)? {
                    let container = as_object(container)?;
                    let container_name = text(container, "name").ok_or(Error::Invalid)?;
                    let Some(state) = optional_object(container, "state")? else {
                        continue;
                    };
                    if let Some(terminated) = optional_object(state, "terminated")? {
                        let exit = match terminated.get("exitCode") {
                            Some(Value::Number(n)) => {
                                n.as_str().parse::<i64>().map_err(|_| Error::Invalid)?
                            }
                            _ => return Err(Error::Invalid),
                        };
                        init_failed |= key == "initContainerStatuses" && exit != 0;
                        evidence.push(Value::Object(Object::from([
                            ("pod".into(), Value::String(name.into())),
                            ("container".into(), Value::String(container_name.into())),
                            (
                                "exit_code".into(),
                                terminated.get("exitCode").unwrap().clone(),
                            ),
                            (
                                "reason".into(),
                                terminated.get("reason").cloned().unwrap_or(Value::Null),
                            ),
                            (
                                "message".into(),
                                Value::String(
                                    text(terminated, "message")
                                        .unwrap_or("")
                                        .chars()
                                        .take(4096)
                                        .collect(),
                                ),
                            ),
                        ])));
                    }
                    if key == "containerStatuses" && container_name == "worker" {
                        let no_previous =
                            optional_object(container, "lastState")?.is_none_or(|s| s.is_empty());
                        worker_waiting = optional_object(state, "waiting")?
                            .is_some_and(|w| text(w, "reason") == Some("PodInitializing"))
                            && no_previous
                            && container
                                .get("restartCount")
                                .is_none_or(|v| v == &Value::from(0_u64));
                    }
                }
            }
        }
        failed_before_worker &= init_failed && worker_waiting;
    }
    let meta = object(task, "metadata")?;
    if evidence.is_empty() {
        evidence = match meta.get("job_terminal_evidence") {
            Some(Value::String(s)) => match json::parse(s).map_err(|_| Error::Invalid)? {
                Value::Array(a) => a,
                _ => return Err(Error::Invalid),
            },
            _ => array(meta, "job_terminal_evidence")?.to_vec(),
        };
    }
    if evidence.len() > 10000 {
        return Err(Error::Invalid);
    }
    let task_status = text(task, "status").ok_or(Error::Invalid)?;
    let terminal_task = matches!(task_status, "completed" | "failed" | "cancelled");
    let readonly = meta.get("job_readonly") == Some(&Value::Bool(true))
        || text(meta, "agent_type") == Some("clone_repo");
    let mut cleanup = terminal_task && (readonly || pods.is_empty());
    if !cleanup && task_status == "completed" {
        for item in &evidence {
            let item = as_object(item)?;
            if text(item, "container").unwrap_or("worker") != "worker" {
                continue;
            }
            if let Some(message) = text(item, "message").filter(|s| !s.is_empty()) {
                // Invalid evidence must not turn into permission to delete.
                if let Ok(Value::Object(audit)) = json::parse(message) {
                    cleanup = remote_audit(&audit)?;
                }
                break;
            }
        }
    }
    if !cleanup && matches!(task_status, "failed" | "cancelled") {
        cleanup = failed_before_worker;
    }
    let failure = if terminal_task {
        None
    } else {
        let mut diagnostics = Vec::new();
        for item in &evidence {
            let item = as_object(item)?;
            if let Some(message) = text(item, "message")
                && let Ok(Value::Object(audit)) = json::parse(message)
                && let Some(diagnostic) = text(&audit, "diagnostic").filter(|d| {
                    matches!(
                        *d,
                        "workspace_storage_insufficient"
                            | "workspace_storage_exhausted"
                            | "workspace_git_auth_failed"
                            | "workspace_hooks_unavailable"
                            | "remote_head_advanced"
                            | "workspace_bootstrap_failed"
                            | "workspace_bootstrap_timeout"
                            | "job_storage_insufficient"
                            | "worker_start_failed"
                            | "worker_exited_before_terminal"
                            | "job_deadline_exceeded"
                    )
                })
            {
                diagnostics.push(diagnostic.to_owned());
            }
        }
        Some(if diagnostics.is_empty() {
            "kubernetes_job_terminated".into()
        } else {
            format!("kubernetes_job_terminated:{}", diagnostics.join(","))
        })
    };
    Ok(Some(Observation {
        evidence,
        pods_absent: pods.is_empty(),
        cleanup,
        failure,
    }))
}
