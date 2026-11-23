//! Idempotent owner creation, bound to an authorized tenant and workspace.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    forgejo::{owner_identity::identities, pull_request::PullRequest},
    json::{self, Object, Value},
};
pub struct Input<'a> {
    pub tenant: &'a str,
    pub workspace: &'a str,
    pub repository: &'a str,
    pub pr: &'a PullRequest,
}
pub struct Created {
    pub task_id: String,
    pub workflow_id: String,
    pub created: bool,
}
pub fn ensure(
    config: &Config,
    input: &Input<'_>,
    mut authorize: impl FnMut(&Object, &Object) -> Result<(), Error>,
) -> Result<Created, Error> {
    let pr = input.pr;
    if !pr.open || input.tenant.is_empty() || input.workspace.is_empty() {
        return Err(Error::Invalid);
    }
    let (task_id, workflow_id) =
        identities(input.repository, pr.number, &pr.head_sha).map_err(|_| Error::Invalid)?;
    let metadata = Object::from([
        (
            "source".into(),
            Value::String("forgejo-review-owner".into()),
        ),
        ("repo".into(), Value::String(input.repository.into())),
        ("pr_number".into(), pr.number.into()),
        ("pr_head_sha".into(), Value::String(pr.head_sha.clone())),
        ("branch_name".into(), Value::String(pr.branch.clone())),
        (
            "review_workflow_id".into(),
            Value::String(workflow_id.clone()),
        ),
        ("review_owner".into(), Value::Bool(true)),
    ]);
    let title = format!("Review PR #{}", pr.number);
    let candidate = Object::from([
        ("id".into(), Value::String(task_id.clone())),
        ("tenant_id".into(), Value::String(input.tenant.into())),
        ("workspace_id".into(), Value::String(input.workspace.into())),
        ("title".into(), Value::String(title.clone())),
        ("status".into(), Value::String("working".into())),
        (
            "agent_type".into(),
            Value::String("review_aggregate".into()),
        ),
        ("metadata".into(), Value::Object(metadata.clone())),
    ]);
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(input.workspace), Some(input.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&candidate, &workspace)?;
    let created=one(&mut c,"WITH t AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,status,metadata) VALUES($1,$2,$3,$4,'Server-owned review aggregate','review_aggregate','working',$5::jsonb) ON CONFLICT(id) DO NOTHING RETURNING id) SELECT to_jsonb(t) FROM t",
        &[Some(&task_id),Some(input.tenant),Some(input.workspace),Some(&title),Some(&json::encode(&Value::Object(metadata)))] )?.is_some();
    let owner = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 FOR UPDATE",
        &[Some(&task_id)],
    )?
    .ok_or(Error::Conflict)?;
    if text(&owner, "tenant_id")? != Some(input.tenant)
        || text(&owner, "workspace_id")? != Some(input.workspace)
    {
        return Err(Error::Conflict);
    }
    let Some(Value::Object(m)) = owner.get("metadata") else {
        return Err(Error::Conflict);
    };
    for (key, value) in [
        ("source", Value::String("forgejo-review-owner".into())),
        ("repo", Value::String(input.repository.into())),
        ("pr_number", pr.number.into()),
        ("pr_head_sha", Value::String(pr.head_sha.clone())),
        ("review_workflow_id", Value::String(workflow_id.clone())),
        ("review_owner", Value::Bool(true)),
    ] {
        if m.get(key) != Some(&value) {
            return Err(Error::Conflict);
        }
    }
    authorize(&owner, &workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Created {
        task_id,
        workflow_id,
        created,
    })
}
