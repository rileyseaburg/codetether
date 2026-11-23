//! Atomic cronjob dispatch under a caller-authorized workspace binding.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_create::create_in_transaction,
    usage::Config,
};
use crate::{
    conversations::access::WorkspaceBinding,
    cron::configuration,
    dispatch::{self, Job},
    execution::store::Publisher,
    json::{Object, Value},
    routing,
    timestamp::Timestamp,
};
#[derive(Clone, Copy)]
pub enum Trigger {
    Manual,
    Scheduled,
}
pub struct Dispatched<E> {
    pub task: crate::execution::AgentTask,
    pub publication: Result<(), E>,
    pub next_run_at: Timestamp,
    pub routing: Value,
}
pub struct Request<'a> {
    pub workspace: &'a WorkspaceBinding,
    pub job_id: &'a str,
    pub run_id: &'a str,
    pub task_id: &'a str,
    pub now: &'a Timestamp,
    pub trigger: Trigger,
    pub user_id: Option<&'a str>,
}
/// Caller must authorize cron execution and obtain a fresh workspace write grant.
/// Stable run/task IDs are allocated before calling; uncertain commits must be
/// reconciled, never retried with new IDs. Scheduled calls recheck due/enabled.
pub fn dispatch<P: Publisher>(
    database: &Config,
    routing: &routing::Config,
    request: Request<'_>,
    publisher: &P,
) -> Result<Option<Dispatched<P::Error>>, Error> {
    let Request {
        workspace,
        job_id,
        run_id,
        task_id,
        now,
        trigger,
        user_id,
    } = request;
    if !workspace.may_write() {
        return Err(Error::Forbidden);
    }
    if [job_id, run_id, task_id]
        .iter()
        .any(|s| s.is_empty() || s.len() > 1024 || s.contains('\0'))
    {
        return Err(Error::Invalid);
    }
    let tenant = workspace.tenant_id();
    let mut conn = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let row = one(
        &mut conn,
        "SELECT to_jsonb(j) FROM cronjobs j WHERE id::text=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(job_id), Some(tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    if row.get("deletion_requested_at").is_some_and(|v| *v != Value::Null) {
        return Err(Error::Forbidden);
    }
    if matches!(trigger, Trigger::Scheduled) {
        if row.get("enabled") != Some(&Value::Bool(true)) {
            return Ok(None);
        }
        if let Some(due) = row.get("next_run_at").filter(|v| **v != Value::Null)
            && now.elapsed_utc_micros(&Timestamp::from_value(due).map_err(|_| Error::Invalid)?) < 0
        {
            return Ok(None);
        }
    }
    let expression = text(&row, "cron_expression")?.ok_or(Error::Invalid)?;
    let zone = text(&row, "timezone")?.unwrap_or("UTC");
    let next = configuration::next_run(
        &Object::from([
            ("cron_expression".into(), Value::String(expression.into())),
            ("timezone".into(), Value::String(zone.into())),
        ]),
        now,
    )
    .map_err(|_| Error::Invalid)?;
    let Some(Value::Object(mut template)) = row.get("task_template").cloned() else {
        return Err(Error::Invalid);
    };
    for key in ["workspace_id", "codebase_id"] {
        if let Some(value) = template.get(key).filter(|v| **v != Value::Null) {
            match value {
                Value::String(id) if id.is_empty() || id == workspace.id() => (),
                _ => return Err(Error::Forbidden),
            }
        }
    }
    template.insert("codebase_id".into(), Value::String(workspace.id().into()));
    let user = if matches!(trigger, Trigger::Manual) {
        user_id.or(text(&row, "user_id")?)
    } else {
        text(&row, "user_id")?
    };
    if let Some(user) = user {
        let allowed = one(
            &mut conn,
            "SELECT jsonb_build_object('allowed',allowed) FROM check_user_task_limits($1)",
            &[Some(user)],
        )?
        .ok_or(Error::Unavailable)?;
        if allowed.get("allowed") != Some(&Value::Bool(true)) {
            return Err(Error::Forbidden);
        }
    }
    let mode = if matches!(trigger, Trigger::Manual) {
        "manual"
    } else {
        "scheduled"
    };
    let mut prepared = dispatch::prepare(
        routing,
        Job {
            id: job_id,
            run_id,
            name: text(&row, "name")?.ok_or(Error::Invalid)?,
            template: &Value::Object(template),
            tenant_id: Some(tenant),
            user_id: user,
            trigger_mode: mode,
        },
    )
    .map_err(|_| Error::Invalid)?;
    let Some(Value::Object(mut metadata)) = prepared.arguments.remove("metadata") else {
        return Err(Error::Invalid);
    };
    for (key, value) in [
        ("tenant_id", tenant),
        ("cronjob_id", job_id),
        ("cronjob_run_id", run_id),
        ("trigger_mode", mode),
    ] {
        metadata.insert(key.into(), Value::String(value.into()));
    }
    metadata.remove("user_id");
    if let Some(user) = user {
        metadata.insert("user_id".into(), Value::String(user.into()));
    }
    prepared
        .arguments
        .insert("metadata".into(), Value::Object(metadata));
    let task = create_in_transaction(&mut conn, workspace, &prepared, task_id, now)?;
    one(&mut conn,"WITH inserted AS (INSERT INTO cronjob_runs(id,cronjob_id,tenant_id,status,started_at,completed_at,duration_ms,task_id,created_at) SELECT $1,j.id,$3,'completed',$5::timestamptz,$5::timestamptz,0,$4,$5::timestamptz FROM cronjobs j WHERE j.id::text=$2 AND j.tenant_id=$3 RETURNING id) SELECT to_jsonb(inserted) FROM inserted",&[Some(run_id),Some(job_id),Some(tenant),Some(task_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    one(&mut conn,"WITH changed AS (UPDATE cronjobs SET run_count=COALESCE(run_count,0)+1,last_run_at=$3::timestamptz,next_run_at=$4::timestamptz,updated_at=$3::timestamptz WHERE id::text=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(job_id),Some(tenant),Some(&now.isoformat()),Some(&next.isoformat())])?.ok_or(Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    drop(conn);
    Ok(Some(Dispatched {
        publication: publisher.publish(&task),
        task,
        next_run_at: next,
        routing: prepared.routing.to_value(),
    }))
}
