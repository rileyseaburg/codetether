//! Persist checkout/requirements snapshots before creating remote work.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    usage::Config,
};
use crate::{
    forgejo::issue_plan::{self, Plan},
    json::{self, Object, Value},
};
use std::net::SocketAddr;
pub struct Target<'a> {
    pub address: SocketAddr,
    pub clone_url: &'a str,
    pub token: &'a str,
}
/// First authorized resolver freezes the plan; retries recheck access and reuse
/// the same snapshot without refetching a moving branch or changing requirements.
pub fn resolve(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Plan, Error> {
    let client =
        issue_plan::Client::new(target.address, b.repository, target.clone_url, target.token)
            .map_err(|_| Error::Invalid)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let row=one(&mut c,"SELECT to_jsonb(r) FROM forgejo_issue_inbox r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 FOR UPDATE",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Forbidden)?;
    if text(&row, "workspace_id")? != Some(b.workspace)
        || text(&row, "worker")? != Some(b.worker)
        || text(&row, "model")? != Some(b.model)
    {
        return Err(Error::Conflict);
    }
    let Some(Value::Object(context)) = row.get("context") else {
        return Err(Error::Invalid);
    };
    let issue = match context.get("number") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?,
        _ => return Err(Error::Invalid),
    };
    let is_pr = match context.get("is_pr") {
        Some(Value::Bool(v)) => *v,
        _ => return Err(Error::Invalid),
    };
    if context.get("actionable") != Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    let mut check = || {
        if super::forgejo_recovery_runtime::paused(b.repository, issue) {
            return Err(Error::Forbidden);
        }
        authorize(&workspace)
    };
    check()?;
    let old = one(
        &mut c,
        "SELECT to_jsonb(p) FROM forgejo_issue_plans p WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",
        &[Some(b.tenant), Some(b.repository), Some(key)],
    )?;
    let plan = if let Some(old) = old {
        if text(&old, "gateway")? != Some(target.address.to_string().as_str()) {
            return Err(Error::Conflict);
        }
        let Some(Value::Object(value)) = old.get("plan") else {
            return Err(Error::Unavailable);
        };
        let plan = Plan::from_object(value).map_err(|_| Error::Unavailable)?;
        if plan.repository != b.repository
            || plan.number != issue
            || (is_pr && (plan.pull_request != issue || plan.related_issue.is_some()))
            || (!is_pr && plan.pull_request != 0 && plan.related_issue.is_none())
            || plan.clone_url != target.clone_url
        {
            return Err(Error::Conflict);
        }
        plan
    } else {
        let mut denied = None;
        let reuse = !matches!(
            std::env::var("FORGEJO_RELATED_PR_REUSE")
                .unwrap_or_else(|_| "1".into())
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "0" | "false" | "no" | "off"
        );
        let result = client.resolve_with_reuse(issue, is_pr, reuse, || {
            check().map_err(|e| {
                denied = Some(e);
                issue_plan::Error::Forbidden
            })
        });
        if let Some(error) = denied {
            return Err(error);
        }
        let plan = result.map_err(|e| match e {
            issue_plan::Error::Forbidden | issue_plan::Error::Fork => Error::Forbidden,
            issue_plan::Error::Closed | issue_plan::Error::HeadAdvanced => Error::Conflict,
            issue_plan::Error::Invalid => Error::Invalid,
            issue_plan::Error::Unavailable => Error::Unavailable,
        })?;
        c.query("INSERT INTO forgejo_issue_plans(tenant_id,repository,delivery_key,gateway,plan) VALUES($1,$2,$3,$4,$5::jsonb)",&[Some(b.tenant),Some(b.repository),Some(key),Some(&target.address.to_string()),Some(&json::encode(&Value::Object(plan.object())))]).map_err(|_|Error::Unavailable)?;
        plan
    };
    if plan.pull_request > 0
        && super::forgejo_recovery_runtime::paused(b.repository, plan.pull_request)
    {
        return Err(Error::Forbidden);
    }
    check()?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(plan)
}
