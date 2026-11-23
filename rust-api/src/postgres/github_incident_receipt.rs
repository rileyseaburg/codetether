//! Reconstruct confirmed incident results from the durable receipt, never by
//! retrying a write. This is historical evidence, not a fresh remote-state check.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_incident_runtime::Outcome,
    github_issue_publish, github_publish,
    usage::Config,
};
use crate::{
    github::{
        comment,
        incident::{Action, Plan},
        issue_create::{Issue, Receipt},
    },
    json::{Object, Value},
};
fn number(row: &Object, key: &str) -> Result<u64, Error> {
    match row.get(key) {
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Conflict),
        _ => Err(Error::Conflict),
    }
}
pub(super) fn load(
    config: &Config,
    binding: &Binding<'_>,
    operation: &str,
    plan: &Plan,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    let sql = match plan.action {
        Action::Create => {
            "SELECT to_jsonb(p) FROM github_issue_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR SHARE"
        }
        Action::Comment { .. } => {
            "SELECT to_jsonb(p) FROM github_comment_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR SHARE"
        }
        Action::Draft => return Err(Error::Invalid),
    };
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
        sql,
        &[
            Some(binding.tenant),
            Some(&binding.installation.to_string()),
            Some(binding.repository),
            Some(operation),
        ],
    )?
    .ok_or(Error::Conflict)?;
    if text(&row, "state")? != Some("sent")
        || text(&row, "workspace_id")? != Some(binding.workspace)
        || text(&row, "worker")? != Some(binding.worker)
        || text(&row, "model")? != Some(binding.model)
    {
        return Err(Error::Conflict);
    }
    let outcome = match plan.action {
        Action::Create => {
            let expected = Issue {
                title: &plan.title,
                body: &plan.body,
                labels: &plan.labels,
            }
            .payload()
            .map_err(|_| Error::Invalid)?;
            if row.get("payload") != Some(&expected) {
                return Err(Error::Conflict);
            }
            let id = number(&row, "issue_id")?;
            let number = number(&row, "issue_number")?;
            Outcome::Issue(github_issue_publish::Outcome::Sent(Receipt {
                id,
                number,
                url: format!("https://github.com/{}/issues/{number}", binding.repository),
            }))
        }
        Action::Comment { number: expected } => {
            if number(&row, "issue_number")? != expected || text(&row, "body")? != Some(&plan.body)
            {
                return Err(Error::Conflict);
            }
            let id = number(&row, "comment_id")?;
            Outcome::Comment(github_publish::Outcome::Sent(comment::Receipt {
                id,
                url: format!(
                    "https://github.com/{}/issues/{expected}#issuecomment-{id}",
                    binding.repository
                ),
            }))
        }
        Action::Draft => return Err(Error::Invalid),
    };
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(outcome)
}
