//! Freeze a triage decision from the completed, bound code task. This record
//! authorizes no remote effects: duplicates still need fresh validation, and
//! comment/closure delivery needs separate durable attempt receipts.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_workflow_journal as journal,
    usage::Config,
};
use crate::{
    forgejo::{
        comments::TriageComment,
        issue_plan::Plan,
        triage::{self, Decision},
        workflow::Phase,
    },
    json::{Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub struct Intent {
    pub code_task: String,
    pub issue: u64,
    pub verdict: String,
    pub duplicate: Option<u64>,
    pub comment: Option<String>,
}
fn object<'a>(row: &'a Object, name: &str) -> Result<&'a Object, Error> {
    match row.get(name) {
        Some(Value::Object(value)) => Ok(value),
        _ => Err(Error::Conflict),
    }
}
fn number(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_str().parse().ok(),
        _ => None,
    }
}
pub fn freeze(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Intent, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let (intent, _) = freeze_on(&mut c, b, key, target, authorize)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(intent)
}
/// Caller owns the transaction; retains workflow/task locks through resolution.
pub(super) fn freeze_on(
    c: &mut super::Session,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(Intent, journal::Snapshot), Error> {
    let snapshot = journal::advance_on(c, b, key, None, &mut authorize)?;
    if snapshot.state.phase() != &Phase::Triage {
        return Err(Error::Conflict);
    }
    let code_task = snapshot.state.parent_task();
    let attempt = snapshot.state.attempt().to_string();
    let row = one(c, "SELECT jsonb_build_object('task',to_jsonb(t),'run',to_jsonb(r)) FROM tasks t JOIN task_runs r ON r.id=t.metadata->>'workflow_run_id' WHERE t.id=$1 FOR SHARE OF t,r", &[Some(code_task)])?.ok_or(Error::Conflict)?;
    let task = object(&row, "task")?;
    let run = object(&row, "run")?;
    let metadata = object(task, "metadata")?;
    if text(task, "tenant_id")? != Some(b.tenant)
        || text(task, "workspace_id")? != Some(b.workspace)
        || text(task, "agent_type")? != Some("build")
        || text(task, "status")? != Some("completed")
        || text(run, "tenant_id")? != Some(b.tenant)
        || text(run, "task_id")? != Some(code_task)
        || text(run, "status")? != Some("completed")
        || text(metadata, "source")? != Some("forgejo-webhook")
        || text(metadata, "repo")? != Some(b.repository)
        || text(metadata, "native_workflow_receipt")? != Some(key)
        || text(metadata, "workflow_stage")? != Some("code")
        || metadata.get("workflow_attempt") != Some(&u64::from(snapshot.state.attempt()).into())
    {
        return Err(Error::Forbidden);
    }
    let plan=one(c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = Plan::from_object(&plan).map_err(|_| Error::Unavailable)?;
    let creation=one(c,"SELECT to_jsonb(t) FROM forgejo_task_creation t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let gateway = target.address.to_string();
    if plan.pull_request != 0
        || plan.repository != b.repository
        || plan.clone_url != target.clone_url
        || text(&creation, "gateway")? != Some(gateway.as_str())
        || metadata.get("forgejo_agent_task_id") != creation.get("remote_task_id")
    {
        return Err(Error::Conflict);
    }
    let saved = one(
        c,
        "SELECT to_jsonb(t) FROM forgejo_triage_intents t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint",
        &[
            Some(b.tenant),
            Some(b.repository),
            Some(key),
            Some(&attempt),
        ],
    )?;
    let intent = if let Some(saved) = saved {
        if text(&saved, "code_task_id")? != Some(code_task)
            || text(&saved, "gateway")? != Some(gateway.as_str())
            || saved.get("issue_number") != Some(&plan.number.into())
        {
            return Err(Error::Conflict);
        }
        let verdict = text(&saved, "verdict")?
            .ok_or(Error::Unavailable)?
            .to_owned();
        let duplicate = match saved.get("duplicate_number") {
            Some(Value::Null) => None,
            Some(value) => Some(number(value).ok_or(Error::Unavailable)?),
            None => return Err(Error::Unavailable),
        };
        let comment = text(&saved, "comment_body")?.map(str::to_owned);
        if let Some(body) = &comment {
            TriageComment::from_recorded(code_task, body).map_err(|_| Error::Unavailable)?;
        }
        Intent {
            code_task: code_task.into(),
            issue: plan.number,
            verdict,
            duplicate,
            comment,
        }
    } else {
        let result = text(task, "result")?.unwrap_or("");
        let decision = triage::parse(result).map_err(|_| Error::Invalid)?;
        let decision = match decision {
            Decision::Duplicate { number } if number == plan.number => Decision::Proceed,
            other => other,
        };
        let (verdict, duplicate) = match &decision {
            Decision::Proceed => ("proceed", None),
            Decision::Duplicate { number } => ("duplicate", Some(*number)),
            Decision::NotNeeded { .. } => ("not_needed", None),
        };
        let comment = if verdict == "proceed" {
            None
        } else {
            Some(
                TriageComment::new(code_task, plan.number, &decision)
                    .map_err(|_| Error::Invalid)?
                    .body()
                    .to_owned(),
            )
        };
        c.query("INSERT INTO forgejo_triage_intents(tenant_id,repository,delivery_key,attempt,code_task_id,gateway,issue_number,verdict,duplicate_number,comment_body) VALUES($1,$2,$3,$4::bigint,$5,$6,$7::bigint,$8,$9::bigint,$10)",&[Some(b.tenant),Some(b.repository),Some(key),Some(&attempt),Some(code_task),Some(&gateway),Some(&plan.number.to_string()),Some(verdict),duplicate.as_ref().map(|n|n.to_string()).as_deref(),comment.as_deref()]).map_err(|_|Error::Unavailable)?;
        Intent {
            code_task: code_task.into(),
            issue: plan.number,
            verdict: verdict.into(),
            duplicate,
            comment,
        }
    };
    let workspace = one(
        c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    Ok((intent, snapshot))
}
