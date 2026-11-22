//! Release planning from a durable snapshot. A plan must be committed with a
//! compare-and-swap/transaction; it is not a completed release or authorization.
use crate::{
    json::{Object, Value},
    protocol::models::ReleaseRequest,
    retry,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseError {
    TaskMismatch,
    NotOwner,
    InvalidStatus,
    InvalidMetadata,
    TranscriptUnavailable,
    RetryMetadata,
}
pub struct ReleaseSnapshot<'a> {
    pub task_id: &'a str,
    pub worker_id: Option<&'a str>,
    pub status: &'a str,
    pub metadata: &'a Object,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseOutcome {
    Completed,
    Failed,
    Cancelled,
    Retry { delay_seconds: u32 },
}
pub struct ReleasePlan {
    pub task_id: String,
    pub expected_worker: String,
    pub expected_status: String,
    pub expected_metadata: Object,
    pub metadata: Object,
    pub outcome: ReleaseOutcome,
    /// Original worker report for audit/hooks, not direct retry-row assignments.
    pub result: Option<String>,
    pub error: Option<String>,
    pub diagnostics: Value,
}
/// Must run after tenant/worker authorization. Transcript lookup must use the
/// same tenant scope and be revalidated in the eventual commit transaction.
pub fn plan_release(
    request: &ReleaseRequest,
    worker_id: &str,
    snapshot: ReleaseSnapshot<'_>,
    policy: &retry::Policy,
    has_transcript: impl FnOnce(&str) -> Result<bool, ()>,
) -> Result<ReleasePlan, ReleaseError> {
    if request.task_id.is_empty() || request.task_id != snapshot.task_id {
        return Err(ReleaseError::TaskMismatch);
    }
    if worker_id.is_empty()
        || snapshot.worker_id != Some(worker_id)
        || !matches!(snapshot.status, "running" | "working")
    {
        return Err(ReleaseError::NotOwner);
    }
    let mut outcome = match request.status.as_str() {
        "completed" => ReleaseOutcome::Completed,
        "failed" => ReleaseOutcome::Failed,
        "cancelled" => ReleaseOutcome::Cancelled,
        _ => return Err(ReleaseError::InvalidStatus),
    };
    let mut metadata = session_metadata(
        snapshot.metadata,
        request.session_id.as_deref(),
        has_transcript,
    )?;
    if let Some(retry) = policy
        .plan(&request.status, request.error.as_deref(), &metadata)
        .map_err(|_| ReleaseError::RetryMetadata)?
    {
        metadata = retry.metadata;
        outcome = ReleaseOutcome::Retry {
            delay_seconds: retry.delay_seconds,
        };
    }
    Ok(ReleasePlan {
        task_id: request.task_id.clone(),
        expected_worker: worker_id.into(),
        expected_status: snapshot.status.into(),
        expected_metadata: snapshot.metadata.clone(),
        metadata,
        outcome,
        result: request.result.clone(),
        error: request.error.clone(),
        diagnostics: request.diagnostics.clone(),
    })
}

/// Preserve a prior transcript while recording the worker's actual session.
/// Callers must authorize the reported session before using this helper.
pub fn session_metadata(
    metadata: &Object,
    session: Option<&str>,
    has_transcript: impl FnOnce(&str) -> Result<bool, ()>,
) -> Result<Object, ReleaseError> {
    let mut metadata = metadata.clone();
    if let Some(session) = session.filter(|s| !s.is_empty()) {
        let existing = match metadata.get("session_id") {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) => s,
            _ => return Err(ReleaseError::InvalidMetadata),
        };
        let keep = !existing.is_empty()
            && existing != session
            && has_transcript(existing).map_err(|_| ReleaseError::TranscriptUnavailable)?;
        metadata.insert(
            if keep {
                "worker_session_id"
            } else {
                "session_id"
            }
            .into(),
            Value::String(session.into()),
        );
    }
    Ok(metadata)
}
