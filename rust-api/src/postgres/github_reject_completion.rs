//! Atomically reject a worker completion when remote proof is definitively absent.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    github_inbox::Binding,
    github_success::{self, Candidate},
    usage::Config,
};
use crate::json::Object;
pub enum Reason {
    MissingPullRequest,
    UnchangedHead,
}
impl Reason {
    pub fn label(&self) -> &'static str {
        match self {
            Self::MissingPullRequest => "missing-pull-request",
            Self::UnchangedHead => "unchanged-head",
        }
    }
}
pub fn reject(
    config: &Config,
    binding: &Binding<'_>,
    expected: &Candidate,
    reason: Reason,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(&expected.task), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    one(&mut c,"SELECT to_jsonb(r) FROM task_runs r WHERE id=$1 AND task_id=$2 AND tenant_id=$3 FOR UPDATE",&[Some(&expected.run),Some(&expected.task),Some(binding.tenant)])?.ok_or(Error::Conflict)?;
    let install = binding.installation.to_string();
    let args = [
        Some(binding.tenant),
        Some(install.as_str()),
        Some(binding.repository),
        Some(binding.workspace),
        Some(expected.task.as_str()),
        Some("false"),
    ];
    let row = one(
        &mut c,
        include_str!("../../sql/github_successes.sql"),
        &args,
    )?
    .ok_or(Error::Conflict)?;
    if github_success::candidate(&row, binding)? != *expected {
        return Err(Error::Conflict);
    }
    if one(&mut c,"SELECT to_jsonb(j) FROM github_review_admissions j WHERE tenant_id=$1 AND parent_task_id=$2 FOR SHARE",&[Some(binding.tenant),Some(&expected.task)])?.is_some() {return Err(Error::Conflict)}
    let operation = format!("terminal:{}", expected.task);
    // The successful publisher locks this same task before reserving. Whichever
    // wins prevents the other from sending or rewriting contradictory evidence.
    if one(&mut c,"SELECT to_jsonb(p) FROM github_comment_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR SHARE",&[args[0],args[1],args[2],Some(&operation)])?.is_some() {return Err(Error::Conflict)}
    let error = format!(
        "GitHub completion verification failed: {}. Verify the expected branch and open pull request before retrying.",
        reason.label()
    );
    one(&mut c,"WITH updated AS (UPDATE tasks SET status='failed',error=$3,updated_at=NOW() WHERE id=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(updated) FROM updated",&[Some(&expected.task),Some(binding.tenant),Some(&error)])?.ok_or(Error::Unavailable)?;
    one(&mut c,"WITH updated AS (UPDATE task_runs SET status='failed',last_error=$3,updated_at=NOW() WHERE id=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(updated) FROM updated",&[Some(&expected.run),Some(binding.tenant),Some(&error)])?.ok_or(Error::Unavailable)?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
