//! Validate live chunk results against admission and immutable snapshot identity.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::{
    forgejo::review_evidence,
    json::{self, Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Pending,
    Approved,
    ChangesRequested,
    Blocked,
}
pub fn observe(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    task_id: &str,
    mut authorize: impl FnMut(&Object, &Object) -> Result<(), Error>,
) -> Result<State, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshots::owner(&mut c, scope)?;
    if text(&owner, "status")? != Some("working") {
        return Err(Error::Conflict);
    }
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if attempt == 0 || meta.get("review_attempt") != Some(&attempt.into()) {
        return Err(Error::Conflict);
    }
    let journal=one(&mut c,"SELECT to_jsonb(j) FROM forgejo_review_chunk_admissions j WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint AND task_id=$4",&[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string()),Some(task_id)])?.ok_or(Error::Forbidden)?;
    let task = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(task_id), Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&owner, &task)?;
    let Some(Value::Number(index)) = journal.get("chunk_index") else {
        return Err(Error::Invalid);
    };
    let index = index
        .as_str()
        .parse::<usize>()
        .map_err(|_| Error::Invalid)?;
    let snapshot = snapshots::stored(&mut c, scope)?.ok_or(Error::Conflict)?;
    let chunk = index
        .checked_sub(1)
        .and_then(|i| snapshot.chunks.get(i))
        .ok_or(Error::Conflict)?;
    let output = validated_output(scope, attempt, chunk, &task)?;
    let Some(Value::Object(meta)) = task.get("metadata") else {
        return Err(Error::Invalid);
    };
    let state = match (
        text(&task, "status")?,
        output.as_ref().and_then(|o| o.get("verdict")),
    ) {
        (Some("pending" | "queued" | "assigned" | "running" | "working" | "in_progress"), _) => {
            State::Pending
        }
        (Some("completed"), Some(Value::String(v))) if v == "APPROVED" => State::Approved,
        (Some("completed"), Some(Value::String(v))) if v == "CHANGES_REQUESTED" => {
            State::ChangesRequested
        }
        _ => State::Blocked,
    };
    match output {
        Some(output) => {
            let value = Value::Object(output);
            if meta.get("review_validated_output") != Some(&value) {
                c.query("UPDATE tasks SET metadata=jsonb_set(metadata,'{review_validated_output}',$3::jsonb),updated_at=NOW() WHERE id=$1 AND tenant_id=$2",&[Some(task_id),Some(scope.tenant),Some(&json::encode(&value))]).map_err(|_|Error::Unavailable)?;
            }
        }
        None if meta.contains_key("review_validated_output") => {
            c.query("UPDATE tasks SET metadata=metadata-'review_validated_output',updated_at=NOW() WHERE id=$1 AND tenant_id=$2",&[Some(task_id),Some(scope.tenant)]).map_err(|_|Error::Unavailable)?;
        }
        None => (),
    }
    authorize(&owner, &task)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(state)
}

pub(super) fn validated_output(
    scope: &Scope<'_>,
    attempt: u64,
    chunk: &review_evidence::Chunk,
    task: &Object,
) -> Result<Option<Object>, Error> {
    let index = chunk.index;
    let Some(Value::Object(meta)) = task.get("metadata") else {
        return Err(Error::Invalid);
    };
    if text(meta, "repo")? != Some(scope.repository)
        || text(meta, "pr_head_sha")? != Some(scope.head)
        || meta.get("pr_number") != Some(&scope.number.into())
        || text(meta, "source")? != Some("forgejo-webhook")
        || text(meta, "workflow_stage")? != Some("review_chunk")
        || text(meta, "review_owner_id")? != Some(scope.owner)
        || text(meta, "review_chunk_sha256")? != Some(chunk.sha256.as_str())
        || meta.get("review_attempt") != Some(&attempt.into())
        || meta.get("review_chunk_index") != Some(&(index as u64).into())
    {
        return Err(Error::Conflict);
    }
    Ok(if text(task, "status")? == Some("completed") {
        review_evidence::parse_result(text(task, "result")?.unwrap_or(""), &chunk.sha256).ok()
    } else {
        None
    })
}
