//! Successful build candidates are bound to immutable admission plans.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    usage::Config,
};
use crate::{
    github::completion::Expected,
    json::{Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub struct Candidate {
    pub task: String,
    pub run: String,
    pub number: u64,
    pub issue: u64,
    pub pull_request: bool,
    pub branch: String,
    pub base_branch: String,
    pub original_head: String,
    pub result: String,
    pub actor: String,
}
impl Candidate {
    pub fn expected(&self) -> Expected<'_> {
        Expected {
            number: self.number,
            pull_request: self.pull_request,
            branch: &self.branch,
            base_branch: &self.base_branch,
            original_head: &self.original_head,
        }
    }
}
pub fn next(
    config: &Config,
    binding: &Binding<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Candidate>, Error> {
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
        include_str!("../../sql/github_successes.sql"),
        &[
            Some(binding.tenant),
            Some(&binding.installation.to_string()),
            Some(binding.repository),
            Some(binding.workspace),
            None,
            Some("false"),
        ],
    )?;
    let result = row.map(|row| candidate(&row, binding)).transpose()?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(Error::Invalid),
    }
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
fn required(row: &Object, key: &str) -> Result<String, Error> {
    text(row, key)?
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or(Error::Invalid)
}
pub(super) fn candidate(row: &Object, binding: &Binding<'_>) -> Result<Candidate, Error> {
    if text(row, "worker")? != Some(binding.worker) || text(row, "model")? != Some(binding.model) {
        return Err(Error::Conflict);
    }
    let plan = object(row, "plan")?;
    if text(plan, "source")? != Some("github-app")
        || text(plan, "repo")? != Some(binding.repository)
        || number(plan, "github_installation_id")? != binding.installation
    {
        return Err(Error::Conflict);
    }
    if text(row, "kind")? == Some("fix") {
        let task = required(row, "id")?;
        if task.len() > 200 || task.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        if text(plan, "workflow_stage")? != Some("fix")
            || number(plan, "pr_number")? != number(row, "pr_number")?
            || text(plan, "pr_head_sha")? != text(row, "original_head")?
        {
            return Err(Error::Conflict);
        }
        return Ok(Candidate {
            task,
            run: required(row, "run_id")?,
            number: number(row, "pr_number")?,
            issue: number(plan, "issue_number")?,
            pull_request: true,
            branch: required(plan, "branch_name")?,
            base_branch: required(plan, "base_branch")?,
            original_head: required(row, "original_head")?,
            result: text(row, "result")?.unwrap_or("").into(),
            actor: text(plan, "trigger_actor_login")?.unwrap_or("").into(),
        });
    }
    let context = object(row, "context")?;
    let item = number(context, "issue_number")?;
    let pull_request = match context.get("pr_number") {
        Some(Value::Null) => false,
        Some(_) => {
            if number(context, "pr_number")? != item {
                return Err(Error::Conflict);
            }
            true
        }
        None => return Err(Error::Invalid),
    };
    let followup = object(object(plan, "post_clone_task")?, "metadata")?;
    if number(
        plan,
        if pull_request {
            "pr_number"
        } else {
            "issue_number"
        },
    )? != item
    {
        return Err(Error::Conflict);
    }
    let task = required(row, "id")?;
    if task.len() > 200 || task.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(Candidate {
        task,
        run: required(row, "run_id")?,
        number: item,
        issue: item,
        pull_request,
        branch: required(
            followup,
            if pull_request {
                "pr_head"
            } else {
                "branch_name"
            },
        )?,
        base_branch: required(
            followup,
            if pull_request {
                "pr_base"
            } else {
                "default_branch"
            },
        )?,
        original_head: required(plan, "github_check_head_sha")?,
        result: text(row, "result")?.unwrap_or("").into(),
        actor: text(context, "actor")?.unwrap_or("").into(),
    })
}
