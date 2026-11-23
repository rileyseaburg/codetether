//! Recognize native GitHub clones using the immutable intake receipt.
use super::{
    Session,
    execution_claim::{Error, one, text},
};
use crate::{
    conversations::worker_sync::WorkerIdentity,
    json::{Object, Value},
};
pub(super) fn admitted(
    c: &mut Session,
    worker: &WorkerIdentity,
    task: &Object,
    metadata: &Object,
) -> Result<bool, Error> {
    let id = text(task, "id")?.ok_or(Error::Invalid)?;
    let Some(receipt) = one(
        c,
        "SELECT to_jsonb(i) FROM github_mention_inbox i WHERE tenant_id=$1 AND task_id=$2 FOR SHARE",
        &[Some(&worker.tenant), Some(id)],
    )?
    else {
        return Ok(false);
    };
    let Some(Value::Object(original)) = receipt.get("admission_metadata") else {
        return Err(Error::Conflict);
    };
    if text(&receipt, "workspace_id")? != text(task, "workspace_id")?
        || text(&receipt, "repository")? != text(metadata, "repo")?
        || receipt.get("installation_id") != metadata.get("github_installation_id")
        || receipt.get("consumed_at").is_none_or(|v| v == &Value::Null)
    {
        return Err(Error::Conflict);
    };
    for key in [
        "source",
        "repo",
        "github_installation_id",
        "issue_number",
        "pr_number",
        "git_url",
        "git_branch",
        "github_check_head_sha",
        "pr_head_sha",
        "post_clone_task",
    ] {
        if original.get(key) != metadata.get(key) {
            return Err(Error::Conflict);
        };
    }
    let run = text(&receipt, "run_id")?.ok_or(Error::Conflict)?;
    one(c,"SELECT jsonb_build_object('id',id) FROM task_runs WHERE id=$1 AND task_id=$2 AND tenant_id=$3 FOR SHARE",&[Some(run),Some(id),Some(&worker.tenant)])?.ok_or(Error::Conflict)?;
    Ok(true)
}
