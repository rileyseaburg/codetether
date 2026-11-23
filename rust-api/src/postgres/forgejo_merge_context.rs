//! Tenant-scoped local proof needed in addition to remote merge eligibility.
//! Call inside the serialized merge transaction; row locks last until its end.
use super::{
    Session,
    execution_claim::{Error, one, text},
};
use crate::{
    forgejo::owner_identity::identities,
    json::{Object, Value},
};
pub struct Scope<'a> {
    pub tenant: &'a str,
    pub repository: &'a str,
    pub number: u64,
    pub issue: u64,
    pub native_task: u64,
    pub head: &'a str,
    /// When enabled, the exact-head owner must be approved in this workspace.
    pub review_workspace: Option<&'a str>,
    pub gateway: &'a str,
}
#[derive(Debug)]
pub struct Ready {
    pub source: Object,
    pub owner: Option<Object>,
    pub receipt: Option<Object>,
}
#[derive(Debug)]
pub enum State {
    Ineligible(&'static str),
    Ready(Ready),
}
fn meta(row: &Object) -> Result<&Object, Error> {
    match row.get("metadata") {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(Error::Invalid),
    }
}
fn positive(row: &Object, key: &str) -> Result<u64, Error> {
    match row.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
        _ => None,
    }
    .filter(|n| *n > 0 && *n <= i64::MAX as u64)
    .ok_or(Error::Invalid)
}
pub fn load(
    c: &mut Session,
    scope: &Scope<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<State, Error> {
    let (owner_id, _) =
        identities(scope.repository, scope.number, scope.head).map_err(|_| Error::Invalid)?;
    if scope.tenant.is_empty()
        || scope.issue == 0
        || scope.issue > i64::MAX as u64
        || scope.native_task == 0
        || scope.native_task > i64::MAX as u64
        || scope
            .review_workspace
            .is_some_and(|w| w.is_empty() || w == "global")
    {
        return Err(Error::Invalid);
    }
    let Some(source) = one(
        c,
        "SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND metadata->>'source'='forgejo-webhook' AND metadata->>'repo'=$2 AND metadata->>'issue_number'=$3 AND metadata->'forgejo_published_pr'->>'number'=$4 AND metadata->>'forgejo_agent_task_id'=$5 ORDER BY created_at DESC,id DESC LIMIT 1 FOR SHARE",
        &[
            Some(scope.tenant),
            Some(scope.repository),
            Some(&scope.issue.to_string()),
            Some(&scope.number.to_string()),
            Some(&scope.native_task.to_string()),
        ],
    )?
    else {
        return Ok(State::Ineligible("not-managed"));
    };
    authorize(&source)?;
    if text(&source, "status")? == Some("cancelled") {
        return Ok(State::Ineligible("source-cancelled"));
    }
    if text(&source, "workspace_id")?.is_none_or(|w| w.is_empty() || w == "global") {
        return Ok(State::Ineligible("writer-workspace-missing"));
    }
    let Some(Value::Object(publication)) = meta(&source)?.get("forgejo_published_pr") else {
        return Err(Error::Invalid);
    };
    if publication.get("automerge_terminal") == Some(&Value::Bool(true)) {
        return Ok(State::Ineligible("already-terminal"));
    }
    let (owner, receipt) = if let Some(workspace) = scope.review_workspace {
        let Some(owner) = one(
            c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(&owner_id), Some(scope.tenant)],
        )?
        else {
            return Ok(State::Ineligible("single-review-not-approved"));
        };
        authorize(&owner)?;
        let m = meta(&owner)?;
        if text(&owner, "status")? != Some("completed")
            || text(&owner, "workspace_id")? != Some(workspace)
            || text(m, "source")? != Some("forgejo-review-owner")
            || m.get("review_owner") != Some(&Value::Bool(true))
            || text(m, "repo")? != Some(scope.repository)
            || m.get("pr_number") != Some(&scope.number.into())
            || text(m, "pr_head_sha")? != Some(scope.head)
            || text(m, "review_verdict")? != Some("APPROVED")
            || m.get("review_published") != Some(&Value::Bool(true))
        {
            return Ok(State::Ineligible("single-review-not-approved"));
        }
        let attempt = positive(m, "review_attempt")?;
        let Some(receipt) = one(
            c,
            "SELECT to_jsonb(d) FROM forgejo_review_decisions d WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint FOR SHARE",
            &[
                Some(scope.tenant),
                Some(&owner_id),
                Some(&attempt.to_string()),
            ],
        )?
        else {
            return Ok(State::Ineligible("review-receipt-missing"));
        };
        let approved = matches!(receipt.get("decision"),Some(Value::Object(d)) if text(d,"verdict")==Ok(Some("APPROVED")));
        if !approved
            || text(&receipt, "state")? != Some("published")
            || text(&receipt, "repository")? != Some(scope.repository)
            || receipt.get("pr_number") != Some(&scope.number.into())
            || text(&receipt, "head_sha")? != Some(scope.head)
            || text(&receipt, "review_state")? != Some("delivered")
            || text(&receipt, "status_state")? != Some("delivered")
            || text(&receipt, "review_gateway")? != Some(scope.gateway)
            || positive(&receipt, "review_id").is_err()
            || positive(&receipt, "status_id").is_err()
        {
            return Ok(State::Ineligible("review-receipt-mismatch"));
        }
        if one(c,"SELECT jsonb_build_object('pending',true) FROM forgejo_owner_retries WHERE tenant_id=$1 AND owner_task_id=$2 AND requested_epoch>consumed_epoch AND requested_epoch>$3::bigint FOR SHARE",
            &[Some(scope.tenant),Some(&owner_id),Some(&attempt.to_string())])?.is_some() {return Ok(State::Ineligible("review-retry-pending"));}
        (Some(owner), Some(receipt))
    } else {
        (None, None)
    };
    // Recheck credentials after reading both the source and approval receipt.
    authorize(&source)?;
    if let Some(owner) = &owner {
        authorize(owner)?;
    }
    Ok(State::Ready(Ready {
        source,
        owner,
        receipt,
    }))
}
