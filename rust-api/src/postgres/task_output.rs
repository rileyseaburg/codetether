//! Durable output append and bounded replay under authoritative task locks.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::{
    conversations::worker_sync::WorkerIdentity,
    json::{self, Object, Value},
    timestamp::Timestamp,
};

pub struct Chunk<'a> {
    pub run: &'a str,
    pub output: &'a str,
    pub event: Option<&'a Object>,
}

pub fn append(
    config: &Config,
    worker: &WorkerIdentity,
    task: &str,
    chunk: Chunk<'_>,
    now: &Timestamp,
) -> Result<Object, Error> {
    if [task, chunk.run, &worker.id, &worker.tenant]
        .iter()
        .any(|v| v.is_empty() || v.len() > 1024 || v.contains('\0'))
        || chunk.output.len() > 65536
        || chunk.output.contains('\0')
    {
        return Err(Error::Invalid);
    }
    let event = chunk.event.map(|v| json::encode(&Value::Object(v.clone())));
    if event.as_ref().is_some_and(|v| v.len() > 65536) {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    if one(&mut conn,"SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 AND status='active' FOR SHARE", &[Some(&worker.id),Some(&worker.tenant)])?.is_none() { return Err(Error::Forbidden); }
    let owned = one(
        &mut conn,
        include_str!("../../sql/lock_output_task.sql"),
        &[Some(task), Some(&worker.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    if text(&owned, "worker_id")? != Some(&worker.id) {
        return Err(Error::Forbidden);
    }
    if text(&owned, "status")? != Some("running") {
        return Err(Error::Conflict);
    }
    let now = now.isoformat();
    if one(&mut conn,"SELECT jsonb_build_object('id',id) FROM task_runs WHERE id=$1 AND task_id=$2 AND tenant_id=$3 AND lease_owner=$4 AND status='running' AND lease_expires_at>$5::timestamptz AND started_at+make_interval(secs=>COALESCE(task_timeout_seconds,600))>$5::timestamptz FOR SHARE", &[Some(chunk.run),Some(task),Some(&worker.tenant),Some(&worker.id),Some(&now)])?.is_none() { return Err(Error::Conflict); }
    let receipt = one(
        &mut conn,
        include_str!("../../sql/append_task_output.sql"),
        &[
            Some(task),
            Some(&worker.id),
            Some(chunk.output),
            Some(&now),
            event.as_deref(),
        ],
    )?
    .ok_or(Error::Unavailable)?;
    super::output_transcript::record(&mut conn, &owned, &chunk, &receipt, &now)?;
    let updated = conn
        .query(
            "UPDATE tasks SET updated_at=GREATEST(updated_at,$2::timestamptz) WHERE id=$1",
            &[Some(task), Some(&now)],
        )
        .map_err(|_| Error::Unavailable)?;
    if updated.command != "UPDATE 1" || updated.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(receipt)
}

/// Authorization runs against the locked task before any output is fetched.
pub fn read(
    config: &Config,
    tenant: &str,
    task: &str,
    since: i64,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Object>, Error> {
    read_limit(config, tenant, task, since, 100, None, authorize)
}
/// Read a single durable frame for demand-driven SSE delivery.
pub fn read_one(
    config: &Config,
    tenant: &str,
    task: &str,
    since: i64,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Object>, Error> {
    read_limit(config, tenant, task, since, 1, None, authorize)
}
/// Read one task chunk only while the task belongs to the requested workspace.
/// Authorization sees both locked resources before output is fetched. Cursors
/// remain task-local; callers must not reuse one task's cursor for another.
pub fn read_workspace_one(
    config: &Config,
    tenant: &str,
    workspace: &str,
    task: &str,
    since: i64,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Object>, Error> {
    if workspace.is_empty() || workspace.len() > 1024 || workspace.contains('\0') {
        return Err(Error::Invalid);
    }
    read_limit(config, tenant, task, since, 1, Some(workspace), authorize)
}
fn read_limit(
    config: &Config,
    tenant: &str,
    task: &str,
    since: i64,
    limit: usize,
    workspace: Option<&str>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Object>, Error> {
    if tenant.is_empty() || task.is_empty() || task.len() > 1024 || since < 0 {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    // Workspace-first locking agrees with workspace admission/mutation paths.
    // Merely reading metadata does not authorize any output.
    let owner = if let Some(workspace) = workspace {
        let Some(owner) = one(
            &mut conn,
            "SELECT jsonb_build_object('id',id,'tenant_id',tenant_id,'type','workspace','worker_id',worker_id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(workspace), Some(tenant)],
        )?
        else {
            return Ok(None);
        };
        Some(owner)
    } else {
        None
    };
    let Some(resource) = one(
        &mut conn,
        "SELECT jsonb_build_object('id',id,'tenant_id',tenant_id,'status',status,'type','task','workspace_id',workspace_id) FROM tasks WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(task), Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    if let Some(workspace) = workspace
        && text(&resource, "workspace_id")? != Some(workspace)
    {
        return Ok(None);
    }
    if let Some(owner) = owner.as_ref() {
        authorize(owner)?;
    }
    authorize(&resource)?;
    let status = resource.get("status").cloned().ok_or(Error::Unavailable)?;
    let found = rows(
        &mut conn,
        include_str!("../../sql/read_task_output.sql"),
        &[
            Some(task),
            Some(&since.to_string()),
            Some(&(limit + 1).to_string()),
        ],
    )?;
    let mut more = found.len() > limit;
    let mut output = Vec::new();
    let mut cursor = since;
    let mut bytes = 0;
    for row in found.into_iter().take(limit) {
        if row.get("_over_limit") == Some(&Value::Bool(true)) {
            if output.is_empty() {
                return Err(Error::Unavailable);
            }
            more = true;
            break;
        }
        let next = match row.get("cursor") {
            Some(Value::Number(n)) => n.as_str().parse::<i64>().map_err(|_| Error::Unavailable)?,
            _ => return Err(Error::Unavailable),
        };
        if next <= cursor {
            return Err(Error::Unavailable);
        }
        let value = Value::Object(row);
        bytes += json::encode(&value).len();
        if bytes > 2 * 1024 * 1024 {
            if output.is_empty() {
                return Err(Error::Unavailable);
            }
            more = true;
            break;
        }
        cursor = next;
        output.push(value);
    }
    command(&mut conn, "ROLLBACK", Transaction::Idle)?;
    Ok(Some(Object::from([
        ("task_id".into(), Value::String(task.into())),
        ("outputs".into(), Value::Array(output)),
        ("total".into(), Value::from(cursor)),
        ("next_cursor".into(), Value::from(cursor)),
        ("has_more".into(), Value::Bool(more)),
        ("status".into(), status),
    ])))
}
