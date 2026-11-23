//! Discover completed reviews using immutable native admission records.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    usage::Config,
};
use crate::{
    github::review_result::{self, Publication},
    json::{Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub struct Completed {
    pub task: String,
    pub run: String,
    pub number: u64,
    pub head: String,
    pub branch: String,
    pub publication: Publication,
}
pub fn next(
    config: &Config,
    binding: &Binding<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Completed>, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let row = one(
        &mut c,
        include_str!("../../sql/github_reviews.sql"),
        &[
            Some(binding.tenant),
            Some(&binding.installation.to_string()),
            Some(binding.repository),
            Some(binding.workspace),
        ],
    )?;
    let result = row.map(|row| completed(&row, binding)).transpose()?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
pub(super) fn completed(row: &Object, binding: &Binding<'_>) -> Result<Completed, Error> {
    let Some(Value::Object(meta)) = row.get("metadata") else {
        return Err(Error::Invalid);
    };
    for (key, expected) in [
        ("source", "github-app"),
        ("workflow_stage", "review"),
        ("repo", binding.repository),
        ("workspace_id", binding.workspace),
        ("target_agent_name", binding.worker),
        ("model_ref", binding.model),
    ] {
        if text(meta, key)? != Some(expected) {
            return Err(Error::Conflict);
        }
    }
    if meta.get("github_installation_id") != Some(&Value::from(binding.installation)) {
        return Err(Error::Conflict);
    }
    let Some(Value::Number(number)) = meta.get("pr_number") else {
        return Err(Error::Invalid);
    };
    let number = number
        .as_str()
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)?;
    let head = text(meta, "pr_head_sha")?.ok_or(Error::Invalid)?;
    if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    let task = text(row, "task")?.ok_or(Error::Invalid)?;
    let run = text(row, "run")?.ok_or(Error::Invalid)?;
    let publication = review_result::build(
        task,
        text(row, "result")?.unwrap_or(""),
        text(row, "error")?.unwrap_or(""),
    )
    .map_err(|_| Error::Invalid)?;
    Ok(Completed {
        task: task.into(),
        run: run.into(),
        number,
        head: head.into(),
        branch: crate::github::checkout::branch(text(meta, "branch_name")?.ok_or(Error::Invalid)?)
            .map_err(|_| Error::Invalid)?,
        publication,
    })
}
