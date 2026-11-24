//! Durable creation handoff from native issue intake to Forgejo-owned tasks.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    usage::Config,
};
use crate::{
    forgejo::task_creation::{self, Create, Created, Operation},
    json::{self, Object, Value},
};
use std::net::SocketAddr;

fn current(
    c: &mut Session,
    b: &Binding<'_>,
    key: &str,
    request: &Create<'_>,
    gateway: &str,
) -> Result<Object, Error> {
    let workspace = one(
        c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let row=one(c,"SELECT to_jsonb(r) FROM forgejo_issue_inbox r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 FOR UPDATE",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Forbidden)?;
    if text(&row, "workspace_id")? != Some(b.workspace)
        || text(&row, "worker")? != Some(b.worker)
        || text(&row, "model")? != Some(b.model)
    {
        return Err(Error::Conflict);
    }
    let Some(Value::Object(context)) = row.get("context") else {
        return Err(Error::Invalid);
    };
    if context.get("actionable") != Some(&Value::Bool(true))
        || !matches!(request.operation, Operation::Fix)
        || context.get("number") != Some(&request.issue.into())
        || context.get("comment_id") != Some(&request.comment.into())
        || text(context, "actor_login")? != Some(request.actor)
        || (context.get("is_pr") == Some(&Value::Bool(true))
            && request.pull_request != request.issue)
    {
        return Err(Error::Conflict);
    }
    let stored_plan=one(c,"SELECT to_jsonb(p) FROM forgejo_issue_plans p WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    if text(&stored_plan, "gateway")? != Some(gateway) {
        return Err(Error::Conflict);
    }
    let Some(Value::Object(value)) = stored_plan.get("plan") else {
        return Err(Error::Conflict);
    };
    let plan = crate::forgejo::issue_plan::Plan::from_object(value).map_err(|_| Error::Conflict)?;
    if plan.repository != b.repository
        || plan.number != request.issue
        || plan.pull_request != request.pull_request
        || plan.head_sha != request.head_sha
    {
        return Err(Error::Conflict);
    }
    // Previously admitted payloads remain replayable across template upgrades.
    // First admission must use this version's deterministic saved-plan prompt.
    let admitted = one(
        c,
        "SELECT payload FROM forgejo_task_creation WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",
        &[Some(b.tenant), Some(b.repository), Some(key)],
    )?;
    if admitted.is_none() {
        let body = text(context, "body")?.ok_or(Error::Conflict)?;
        let expected =
            crate::forgejo::issue_prompt::build(&plan, body).map_err(|_| Error::Invalid)?;
        if request.prompt != expected {
            return Err(Error::Conflict);
        }
    }
    if super::forgejo_recovery_runtime::paused(b.repository, request.issue)
        || (request.pull_request > 0
            && super::forgejo_recovery_runtime::paused(b.repository, request.pull_request))
    {
        return Err(Error::Forbidden);
    }
    Ok(workspace)
}
fn stored(
    c: &mut Session,
    b: &Binding<'_>,
    key: &str,
    gateway: &str,
    payload: &Value,
) -> Result<Option<Created>, Error> {
    let row=one(c,"SELECT to_jsonb(r) FROM forgejo_task_creation r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 FOR UPDATE",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    if text(&row, "gateway")? != Some(gateway) || row.get("payload") != Some(payload) {
        return Err(Error::Conflict);
    }
    match row.get("remote_task_id") {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(Some(Created {
            id: n.as_str().parse().map_err(|_| Error::Unavailable)?,
            html_url: text(&row, "html_url")?.ok_or(Error::Unavailable)?.into(),
        })),
        _ => Err(Error::Unavailable),
    }
}
/// The request must come from an authorized, frozen checkout/requirements plan.
/// Persist before HTTP; hold the receipt lock through creation and confirmation.
/// Unknown responses leave the exact payload/key pending for subsequent retry.
pub fn deliver(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    address: SocketAddr,
    token: &str,
    request: &Create<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Created, Error> {
    let client =
        task_creation::Client::new(address, b.repository, token).map_err(|_| Error::Invalid)?;
    let payload = request.payload().map_err(|_| Error::Invalid)?;
    let gateway = address.to_string();
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let workspace = current(&mut c, b, key, request, &gateway)?;
    authorize(&workspace)?;
    c.query("INSERT INTO forgejo_task_creation(tenant_id,repository,delivery_key,gateway,idempotency_key,payload) VALUES($1,$2,$3,$4,$5,$6::jsonb) ON CONFLICT DO NOTHING",&[Some(b.tenant),Some(b.repository),Some(key),Some(&gateway),Some(request.idempotency_key),Some(&json::encode(&payload))]).map_err(|_|Error::Unavailable)?;
    let existing = stored(&mut c, b, key, &gateway, &payload)?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    if let Some(result) = existing {
        return Ok(result);
    }

    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let workspace = current(&mut c, b, key, request, &gateway)?;
    authorize(&workspace)?;
    if let Some(result) = stored(&mut c, b, key, &gateway, &payload)? {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(result);
    }
    let mut denied = None;
    let result = client.create(request, || {
        let check = if super::forgejo_recovery_runtime::paused(b.repository, request.issue)
            || (request.pull_request > 0
                && super::forgejo_recovery_runtime::paused(b.repository, request.pull_request))
        {
            Err(Error::Forbidden)
        } else {
            authorize(&workspace)
        };
        check.map_err(|e| {
            denied = Some(e);
            task_creation::Error::Forbidden
        })
    });
    if let Some(error) = denied {
        return Err(error);
    }
    let result = result.map_err(|e| match e {
        task_creation::Error::Invalid => Error::Invalid,
        task_creation::Error::Forbidden => Error::Forbidden,
        task_creation::Error::OutcomeUnknown => Error::OutcomeUnknown,
    })?;
    authorize(&workspace)?;
    c.query("UPDATE forgejo_task_creation SET remote_task_id=$4::bigint,html_url=$5,updated_at=NOW() WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key),Some(&result.id.to_string()),Some(&result.html_url)]).map_err(|_|Error::OutcomeUnknown)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
