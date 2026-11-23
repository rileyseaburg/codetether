//! Validate the local approved review against its immutable admission and
//! confirmed GitHub publication. The caller supplies fresh PR proof and must
//! still check live GitHub feedback/CI before reserving or submitting a merge.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_review_completed,
    usage::Config,
};
use crate::{
    github::{completion::Proof, merge_plan, review_plan::Context, task_plan::Plan},
    json::{Object, Value},
};

pub struct Prepared {
    pub review_task: String,
    pub review_run: String,
    pub review_id: u64,
    pub plan: Plan,
}

pub fn prepare(
    config: &Config,
    binding: &Binding<'_>,
    review_task: &str,
    proof: &Proof,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Prepared, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    // Match the task-before-workspace lock ordering used by follow-up admission.
    one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(review_task), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let installation = binding.installation.to_string();
    let row = one(&mut c,
        "SELECT jsonb_build_object('task',t.id,'run',r.id,'result',t.result,'error',t.error,'metadata',j.metadata) FROM github_review_admissions j JOIN tasks t ON t.id=j.task_id AND t.tenant_id=j.tenant_id AND t.workspace_id=j.workspace_id JOIN task_runs r ON r.id=j.run_id AND r.task_id=t.id AND r.tenant_id=j.tenant_id WHERE j.tenant_id=$1 AND j.installation_id=$2::bigint AND j.repository=$3 AND j.workspace_id=$4 AND t.id=$5 AND t.status='completed' AND r.status='completed' FOR SHARE OF r,j",
        &[Some(binding.tenant),Some(&installation),Some(binding.repository),Some(binding.workspace),Some(review_task)])?.ok_or(Error::Conflict)?;
    let completed = github_review_completed::completed(&row, binding)?;
    if completed.publication.verdict != Some("APPROVED")
        || proof.number != completed.number
        || proof.head != completed.head
        || proof.branch != completed.branch
    {
        return Err(Error::Conflict);
    }
    let operation = format!("review:{review_task}");
    let publication = one(&mut c,
        "SELECT to_jsonb(p) FROM github_review_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 AND state='sent' FOR SHARE",
        &[Some(binding.tenant),Some(&installation),Some(binding.repository),Some(&operation)])?.ok_or(Error::Conflict)?;
    for (key, expected) in [
        ("workspace_id", binding.workspace),
        ("worker", binding.worker),
        ("model", binding.model),
        ("body", completed.publication.body.as_str()),
        ("commit_sha", completed.head.as_str()),
        ("event", "APPROVE"),
    ] {
        if text(&publication, key)? != Some(expected) {
            return Err(Error::Conflict);
        }
    }
    if publication.get("pr_number") != Some(&Value::from(completed.number)) {
        return Err(Error::Conflict);
    }
    let review_id = number(&publication, "review_id")?;
    let Some(Value::Object(prior)) = row.get("metadata") else {
        return Err(Error::Invalid);
    };
    let plan = merge_plan::build(
        &Context {
            repository: binding.repository,
            issue: number(prior, "issue_number")?,
            installation: binding.installation,
            parent_task: review_task,
            workspace: binding.workspace,
            worker: binding.worker,
            model: binding.model,
            actor: text(prior, "trigger_actor_login")?.unwrap_or(""),
        },
        proof,
        prior,
        text(&row, "result")?.unwrap_or(""),
    )
    .map_err(|_| Error::Conflict)?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Prepared {
        review_task: completed.task,
        review_run: completed.run,
        review_id,
        plan,
    })
}
fn number(row: &Object, key: &str) -> Result<u64, Error> {
    match row.get(key) {
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
