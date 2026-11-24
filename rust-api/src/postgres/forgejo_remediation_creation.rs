//! Persist remediation creation intent before I/O and reuse it on uncertain outcomes.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_remediation_verification::verify_on,
    usage::Config,
};
use crate::{
    forgejo::{
        remediation::Request,
        remediation_provenance::Key,
        task_creation::{self, Created},
    },
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};

pub struct Target<'a> {
    pub address: SocketAddr,
    pub token: &'a str,
    pub key: Key<'a>,
}

fn current(c: &mut Session, b: &Binding<'_>, request: &Request) -> Result<Object, Error> {
    if request.repository() != b.repository {
        return Err(Error::Forbidden);
    }
    if super::forgejo_recovery_runtime::paused(b.repository, request.pull_request()) {
        return Err(Error::Conflict);
    }
    let workspace = one(
        c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(b.tenant), Some(b.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    let row=one(c,"SELECT to_jsonb(r) FROM forgejo_remediation_inbox r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3 FOR UPDATE",&[Some(b.tenant),Some(b.repository),Some(request.head())])?.ok_or(Error::Conflict)?;
    if text(&row, "workspace_id")? != Some(b.workspace)
        || text(&row, "worker")? != Some(b.worker)
        || text(&row, "model")? != Some(b.model)
        || row.get("request") != Some(&request.to_value())
    {
        return Err(Error::Conflict);
    }
    Ok(workspace)
}
fn stored(
    c: &mut Session,
    b: &Binding<'_>,
    request: &Request,
    gateway: &str,
    payload: &Value,
) -> Result<Option<Created>, Error> {
    let Some(row) = one(
        c,
        "SELECT to_jsonb(r) FROM forgejo_remediation_creation r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3 FOR UPDATE",
        &[Some(b.tenant), Some(b.repository), Some(request.head())],
    )?
    else {
        return Ok(None);
    };
    if text(&row, "gateway")? != Some(gateway)
        || text(&row, "idempotency_key")? != Some(request.idempotency_key().as_str())
        || row.get("payload") != Some(payload)
    {
        return Err(Error::Conflict);
    }
    match row.get("remote_task_id") {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(Some(Created {
            id: n.as_str().parse().map_err(|_| Error::Invalid)?,
            html_url: text(&row, "html_url")?.ok_or(Error::Invalid)?.into(),
        })),
        _ => Err(Error::Invalid),
    }
}
/// Reauthorization and fresh author evidence are required before each send.
/// A confirmed receipt can be retrieved without requiring the old head to remain
/// current. A pending request keeps its exact payload, destination and key.
pub fn deliver(
    config: &Config,
    b: &Binding<'_>,
    request: &Request,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Created, Error> {
    let client = task_creation::Client::new(target.address, b.repository, target.token)
        .map_err(|_| Error::Invalid)?;
    let verifier = LocalClient::new(target.address, Duration::from_secs(30))
        .map_err(|_| Error::Invalid)?
        .with_token(target.token)
        .map_err(|_| Error::Invalid)?;
    let payload = request.creation_payload();
    let encoded = json::encode(&payload);
    if encoded.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let gateway = target.address.to_string();
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = current(&mut c, b, request)?;
    authorize(&workspace)?;
    if let Some(receipt) = stored(&mut c, b, request, &gateway, &payload)? {
        authorize(&workspace)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(receipt);
    }
    verify_on(&mut c, b, request, &verifier, &target.key, &mut authorize)?;
    c.query("INSERT INTO forgejo_remediation_creation(tenant_id,repository,head_sha,gateway,idempotency_key,payload) VALUES($1,$2,$3,$4,$5,$6::jsonb) ON CONFLICT DO NOTHING",&[Some(b.tenant),Some(b.repository),Some(request.head()),Some(&gateway),Some(&request.idempotency_key()),Some(&encoded)]).map_err(|_|Error::Unavailable)?;
    // Includes cross-tenant idempotency collisions, whose row is never visible here.
    let exists=one(&mut c,"SELECT to_jsonb(r) FROM forgejo_remediation_creation r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3",&[Some(b.tenant),Some(b.repository),Some(request.head())])?.ok_or(Error::Conflict)?;
    if exists.get("payload") != Some(&payload) {
        return Err(Error::Conflict);
    }
    stored(&mut c, b, request, &gateway, &payload)?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;

    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = current(&mut c, b, request)?;
    authorize(&workspace)?;
    if let Some(receipt) = stored(&mut c, b, request, &gateway, &payload)? {
        authorize(&workspace)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(receipt);
    }
    verify_on(&mut c, b, request, &verifier, &target.key, &mut authorize)?;
    let mut denied = None;
    let receipt = client.create_remediation(request, || {
        let check = if super::forgejo_recovery_runtime::paused(b.repository, request.pull_request())
        {
            Err(Error::Conflict)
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
    let receipt = receipt.map_err(|e| match e {
        task_creation::Error::Invalid => Error::Invalid,
        task_creation::Error::Forbidden => Error::Forbidden,
        task_creation::Error::OutcomeUnknown => Error::OutcomeUnknown,
    })?;
    authorize(&workspace).map_err(|_| Error::OutcomeUnknown)?;
    c.query("UPDATE forgejo_remediation_creation SET remote_task_id=$4::bigint,html_url=$5,updated_at=clock_timestamp() WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3",&[Some(b.tenant),Some(b.repository),Some(request.head()),Some(&receipt.id.to_string()),Some(&receipt.html_url)]).map_err(|_|Error::OutcomeUnknown)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(receipt)
}

/// Durable API submission: record claims, reconcile creation, initialize history.
/// Partial progress is retained for an identical retry and the background worker.
pub fn submit(
    config: &Config,
    binding: &Binding<'_>,
    request: &Request,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Created, Error> {
    super::forgejo_remediation_inbox::accept(config, binding, request, &mut authorize)?;
    let created = deliver(config, binding, request, target, &mut authorize)?;
    super::forgejo_workflow_journal::advance_remediation(
        config,
        binding,
        request.head(),
        None,
        &mut authorize,
    )?;
    Ok(created)
}
