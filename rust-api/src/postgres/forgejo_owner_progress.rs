//! Recover the next owner action from durable state, never process-local progress.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::json::{Object, Value};
#[derive(Debug)]
pub enum Progress {
    Prepare,
    Ready {
        total: usize,
        admitted: Vec<(usize, String)>,
        cancelled_chunks: bool,
    },
    Staged(String),
    Published(String),
    Cancelled,
    Cancelling,
    CancellingChunks,
}
pub fn load(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Progress, Error> {
    if attempt == 0 || attempt > i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshots::owner(&mut c, scope)?;
    authorize(&owner)?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if let Some(old) = meta.get("review_attempt") {
        if old != &attempt.into() {
            return Err(Error::Conflict);
        }
    } else if attempt != 1 {
        return Err(Error::Conflict);
    }
    let status = text(&owner, "status")?.ok_or(Error::Invalid)?;
    let decision = one(
        &mut c,
        "SELECT to_jsonb(d) FROM forgejo_review_decisions d WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint",
        &[
            Some(scope.tenant),
            Some(scope.owner),
            Some(&attempt.to_string()),
        ],
    )?;
    let progress = if status == "cancelled" {
        Progress::Cancelled
    } else if meta.get("review_owner_cancel_requested_attempt") == Some(&attempt.into()) {
        Progress::Cancelling
    } else if meta.get("review_chunks_cancel_pending_attempt") == Some(&attempt.into()) {
        Progress::CancellingChunks
    } else if let Some(d) = decision {
        if text(&d, "repository")? != Some(scope.repository)
            || text(&d, "head_sha")? != Some(scope.head)
            || d.get("pr_number") != Some(&scope.number.into())
        {
            return Err(Error::Conflict);
        }
        let Some(Value::Object(report)) = d.get("decision") else {
            return Err(Error::Invalid);
        };
        let verdict = text(report, "verdict")?.ok_or(Error::Invalid)?;
        if !matches!(verdict, "APPROVED" | "CHANGES_REQUESTED" | "BLOCKED") {
            return Err(Error::Invalid);
        }
        match (text(&d, "state")?, status) {
            (Some("pending"), "working") => Progress::Staged(verdict.into()),
            (Some("published"), "completed" | "failed")
                if text(&d, "review_state")? == Some("delivered")
                    && text(&d, "status_state")? == Some("delivered") =>
            {
                Progress::Published(verdict.into())
            }
            _ => return Err(Error::Conflict),
        }
    } else {
        if !matches!(status, "pending" | "working" | "running") {
            return Err(Error::Conflict);
        }
        let snapshot = snapshots::stored(&mut c, scope)?;
        if let Some(snapshot) = snapshot.filter(|_| {
            meta.contains_key("review_attempt")
                && meta.contains_key("review_context")
                && meta.contains_key("review_safe_worker")
        }) {
            let total = snapshot.chunks.len();
            let journal = rows(
                &mut c,
                "SELECT to_jsonb(j) FROM forgejo_review_chunk_admissions j WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint ORDER BY chunk_index LIMIT 129",
                &[
                    Some(scope.tenant),
                    Some(scope.owner),
                    Some(&attempt.to_string()),
                ],
            )?;
            if journal.len() > total {
                return Err(Error::Conflict);
            }
            let mut admitted = Vec::new();
            for (offset, j) in journal.iter().enumerate() {
                // Admission is sequential; gaps must not be mistaken for completed batches.
                if j.get("chunk_index") != Some(&((offset + 1) as u64).into()) {
                    return Err(Error::Conflict);
                }
                admitted.push((
                    offset + 1,
                    text(j, "task_id")?.ok_or(Error::Invalid)?.into(),
                ));
            }
            Progress::Ready {
                total,
                admitted,
                cancelled_chunks: meta.get("review_chunks_cancelled_attempt")
                    == Some(&attempt.into()),
            }
        } else {
            Progress::Prepare
        }
    };
    authorize(&owner)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(progress)
}
