//! Atomic ownership and run leasing. The caller supplies a verified worker and
//! trusted server time. No claim is successful before COMMIT is confirmed.
use super::{Session, Transaction, usage::Config};
use crate::{
    conversations::worker_sync::WorkerIdentity,
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
    workers,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Conflict,
    Unavailable,
    OutcomeUnknown,
}

pub fn claim(
    config: &Config,
    worker: &WorkerIdentity,
    task_id: &str,
    lease_seconds: u32,
    now: &Timestamp,
) -> Result<Object, Error> {
    claim_inner(config, worker, task_id, lease_seconds, now, false, None)
}

/// Resume an existing execution only; never create a run as a side effect.
pub fn resume(
    config: &Config,
    worker: &WorkerIdentity,
    task_id: &str,
    lease_seconds: u32,
    now: &Timestamp,
) -> Result<Object, Error> {
    claim_inner(config, worker, task_id, lease_seconds, now, true, None)
}

pub struct Selection<'a> {
    pub run: &'a str,
    pub model: Option<&'a str>,
    pub capabilities: Option<&'a [String]>,
}
pub fn claim_selected(
    config: &Config,
    worker: &WorkerIdentity,
    task: &str,
    now: &Timestamp,
    selection: &Selection<'_>,
) -> Result<Object, Error> {
    claim_inner(config, worker, task, 3600, now, false, Some(selection))
}

fn claim_inner(
    config: &Config,
    worker: &WorkerIdentity,
    task_id: &str,
    lease_seconds: u32,
    now: &Timestamp,
    resume: bool,
    selection: Option<&Selection<'_>>,
) -> Result<Object, Error> {
    if task_id.is_empty()
        || task_id.len() > 1024
        || worker.id.is_empty()
        || worker.tenant.is_empty()
        || !(1..=3600).contains(&lease_seconds)
    {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    super::tenant_stop::admit(&mut connection, &worker.tenant)?;
    // Lock ordering is tenant, worker, task, workspace, then runs. Registration/removal
    // cannot change the verified worker's durable tenant during a claim.
    let registered = one(
        &mut connection,
        "SELECT to_jsonb(w) FROM workers w WHERE worker_id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(&worker.id), Some(&worker.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let task = one(
        &mut connection,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(task_id), Some(&worker.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    if let Some(value) = task
        .get("retry_available_at")
        .filter(|v| **v != Value::Null)
    {
        let available = Timestamp::from_value(value).map_err(|_| Error::Unavailable)?;
        if now.elapsed_utc_micros(&available) < 0 {
            return Err(Error::Conflict);
        }
    }
    let status = text(&task, "status")?.ok_or(Error::Unavailable)?;
    if !matches!(status, "pending" | "assigned" | "running") {
        return Err(Error::Conflict);
    }
    let metadata = match task.get("metadata") {
        Some(Value::Object(value)) => value.clone(),
        None | Some(Value::Null) => Object::new(),
        _ => return Err(Error::Unavailable),
    };
    // A legacy repeat dispatch can leave the previous epoch pending. Only the
    // durable current link may start work, regardless of notification order.
    if metadata.contains_key("board") {
        one(&mut connection, "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
            &[Some(&worker.tenant)])?.ok_or(Error::Unavailable)?;
        one(&mut connection, "SELECT jsonb_build_object('ticket_id',t.id)
            FROM ticket_task_links l JOIN tickets t ON t.id=l.ticket_id AND t.tenant_id=l.tenant_id
            WHERE l.tenant_id=$1 AND l.task_id=$2 AND l.status IN ('queued','running')
              AND t.active_task_id=l.task_id AND t.claim_epoch=l.claim_epoch
            FOR SHARE OF t",
            &[Some(&worker.tenant), Some(task_id)])?.ok_or(Error::Conflict)?;
    }
    let name = text(&registered, "name")?.ok_or(Error::Unavailable)?;
    if text(&registered, "status")? != Some("active") {
        return Err(Error::Forbidden);
    }
    let capabilities = caps(registered.get("capabilities"))?;
    let workspace = text(&task, "workspace_id")?;
    let owns = if let Some(id) =
        workspace.filter(|id| !matches!(*id, "" | "global" | "__pending__"))
    {
        let bound = one(
            &mut connection,
            "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(id), Some(&worker.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        if status!="running" && one(&mut connection,"SELECT jsonb_build_object('paused',true) FROM workspace_watch_controls WHERE workspace_id=$1 AND tenant_id=$2 AND NOT enabled",&[Some(id),Some(&worker.tenant)])?.is_some(){return Err(Error::Conflict);}
        if status != "running" {
            super::knative_cleanup::check_new_work(&mut connection, &worker.tenant, id)?;
        }
        text(&bound, "worker_id")? == Some(worker.id.as_str())
    } else {
        true
    };
    let runs = rows(
        &mut connection,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND status IN ('queued','running') ORDER BY created_at DESC,id DESC LIMIT 2 FOR UPDATE",
        &[Some(task_id)],
    )?;
    if runs.len() > 1 {
        return Err(Error::Conflict);
    }
    let run = runs.into_iter().next();
    if resume && run.is_none() {
        return Err(Error::Conflict);
    }
    if let Some(run) = &run
        && text(run, "tenant_id")?.is_some_and(|tenant| tenant != worker.tenant)
    {
        return Err(Error::Forbidden);
    }
    let model = run
        .as_ref()
        .map(|r| text(r, "model_ref"))
        .transpose()?
        .flatten()
        .or(text(&metadata, "model_ref")?)
        .or(text(&task, "model")?);
    if let Some(selected) = selection {
        let existing = run.as_ref().ok_or(Error::Conflict)?;
        if text(existing, "id")? != Some(selected.run) || model != selected.model {
            return Err(Error::Conflict);
        }
    }
    let required = caps(
        run.as_ref()
            .and_then(|r| r.get("required_capabilities"))
            .filter(|v| !matches!(v, Value::Null))
            .or_else(|| metadata.get("required_capabilities")),
    )?;
    if let Some(offered) = selection.and_then(|s| s.capabilities)
        && required.iter().any(|cap| !offered.contains(cap))
    {
        return Err(Error::Forbidden);
    }
    let target_agent = run
        .as_ref()
        .map(|r| text(r, "target_agent_name"))
        .transpose()?
        .flatten()
        .filter(|v| !v.is_empty())
        .or(text(&metadata, "target_agent_name")?);
    let target_worker = text(&metadata, "target_worker_id")?;
    let candidate = workers::Worker {
        id: &worker.id,
        agent_name: name,
        busy: false,
        codebases: &[],
        capabilities: &capabilities,
    };
    let routed = workers::Task {
        codebase_id: workspace,
        target_agent,
        target_worker,
        agent_type: text(&task, "agent_type")?,
        required_capabilities: &required,
    };
    if workers::notification_eligibility(&candidate, &routed, Some(owns))
        != workers::Eligibility::Eligible
    {
        return Err(Error::Forbidden);
    }
    if let Some(run) = &run
        && text(run, "status")? == Some("queued")
        && let Some(deadline) = run.get("deadline_at").filter(|v| **v != Value::Null)
    {
        let deadline = Timestamp::from_value(deadline).map_err(|_| Error::Unavailable)?;
        if now.elapsed_utc_micros(&deadline) >= 0 { return Err(Error::Conflict); }
    }
    let expired = if let Some(run) = &run {
        match run.get("lease_expires_at") {
            Some(Value::String(value)) => {
                now.elapsed_utc_micros(
                    &Timestamp::from_value(&Value::String(value.clone()))
                        .map_err(|_| Error::Unavailable)?,
                ) >= 0
            }
            None | Some(Value::Null) => false,
            _ => return Err(Error::Unavailable),
        }
    } else {
        false
    };
    if let Some(owner) = run
        .as_ref()
        .map(|r| text(r, "lease_owner"))
        .transpose()?
        .flatten()
        && owner != worker.id
        && !expired
    {
        return Err(Error::Conflict);
    }
    if text(&task, "worker_id")?.is_some_and(|owner| owner != worker.id) && !expired {
        return Err(Error::Conflict);
    }
    if status == "running" && run.is_none() {
        return Err(Error::Conflict);
    }
    if selection.is_some()
        && !expired
        && run
            .as_ref()
            .map(|r| text(r, "lease_owner"))
            .transpose()?
            .flatten()
            .is_some()
    {
        return Err(Error::Conflict);
    }
    let response_model = model
        .map(|s| Value::String(s.into()))
        .unwrap_or(Value::Null);
    let response_target = target_agent
        .map(|s| Value::String(s.into()))
        .unwrap_or(Value::Null);
    let now = now.isoformat();
    let run_id = if let Some(run) = run {
        text(&run, "id")?.ok_or(Error::Unavailable)?.to_owned()
    } else {
        let id = Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated();
        let inserted=connection.query("INSERT INTO task_runs(id,task_id,tenant_id,status,created_at,updated_at) VALUES($1,$2,$3,'queued',$4::timestamptz,$4::timestamptz)",&[Some(&id),Some(task_id),Some(&worker.tenant),Some(&now)]).map_err(|_|Error::Unavailable)?;
        if inserted.command != "INSERT 0 1" || inserted.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        id
    };
    if one(&mut connection,"SELECT jsonb_build_object('id',id) FROM execution_cancellation_requests WHERE tenant_id=$1 AND task_id=$2 AND acknowledged_at IS NULL LIMIT 1",&[Some(&worker.tenant),Some(task_id)])?.is_some() {
        return Err(Error::Conflict);
    }
    let lease = lease_seconds.to_string();
    let mut receipt = one(
        &mut connection,
        include_str!("../../sql/claim_execution_run.sql"),
        &[
            Some(&run_id),
            Some(&worker.id),
            Some(&now),
            Some(&lease),
            Some(&worker.tenant),
            Some(if resume { "true" } else { "false" }),
        ],
    )?
    .ok_or(Error::Conflict)?;
    let updated=connection.query("UPDATE tasks SET status='running',worker_id=$2,started_at=COALESCE(started_at,$3::timestamptz),updated_at=$3::timestamptz WHERE id=$1 AND tenant_id=$4",&[Some(task_id),Some(&worker.id),Some(&now),Some(&worker.tenant)]).map_err(|_|Error::Unavailable)?;
    if updated.command != "UPDATE 1" || updated.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    receipt.insert("model_ref".into(), response_model);
    receipt.insert("target_agent_name".into(), response_target);
    receipt.insert(
        "priority".into(),
        task.get("priority").cloned().unwrap_or(Value::Null),
    );
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(receipt)
}
pub(super) fn command(
    connection: &mut Session,
    sql: &str,
    state: Transaction,
) -> Result<(), Error> {
    let result = connection.query(sql, &[]).map_err(|_| Error::Unavailable)?;
    if result.command != sql || result.transaction != state {
        return Err(Error::Unavailable);
    }
    Ok(())
}
pub(super) fn rows(
    connection: &mut Session,
    sql: &str,
    args: &[Option<&str>],
) -> Result<Vec<Object>, Error> {
    let result = connection
        .query(sql, args)
        .map_err(|_| Error::Unavailable)?;
    if result.transaction != Transaction::InTransaction
        || result.columns.len() != 1
        || !result.command.starts_with("SELECT ")
    {
        return Err(Error::Unavailable);
    }
    result
        .rows
        .into_iter()
        .map(|row| {
            let [Some(raw)] = row.as_slice() else {
                return Err(Error::Unavailable);
            };
            match json::parse(raw) {
                Ok(Value::Object(row)) => Ok(row),
                _ => Err(Error::Unavailable),
            }
        })
        .collect()
}
pub(super) fn one(
    connection: &mut Session,
    sql: &str,
    args: &[Option<&str>],
) -> Result<Option<Object>, Error> {
    let mut found = rows(connection, sql, args)?;
    if found.len() > 1 {
        return Err(Error::Unavailable);
    }
    Ok(found.pop())
}
pub(super) fn text<'a>(row: &'a Object, key: &str) -> Result<Option<&'a str>, Error> {
    match row.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(v)) => Ok(Some(v)),
        _ => Err(Error::Unavailable),
    }
}
fn caps(value: Option<&Value>) -> Result<Vec<String>, Error> {
    match value {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(values)) if values.iter().all(|v| matches!(v, Value::String(_))) => {
            Ok(workers::normalize_capabilities(value.unwrap()))
        }
        _ => Err(Error::Unavailable),
    }
}
