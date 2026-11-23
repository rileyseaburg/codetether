//! Bounded stale-worker recovery. Each task transition commits independently.
use super::{
    Session, Transaction,
    conversation_runtime::Runtime,
    execution_claim::{Error, command, one, rows, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    usage::Config,
};
use crate::{
    execution::AgentTask,
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/agent/tasks/stuck/recover";
#[derive(Clone)]
pub struct Options {
    pub timeout: u32,
    pub max_attempts: u32,
    pub limit: u32,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            timeout: 300,
            max_attempts: 3,
            limit: 100,
        }
    }
}
impl Options {
    pub fn from_environment() -> Result<Self, Error> {
        let number = |key: &str, default| match std::env::var(key) {
            Ok(v) => v.parse::<u32>().map_err(|_| Error::Invalid),
            Err(std::env::VarError::NotPresent) => Ok(default),
            Err(_) => Err(Error::Invalid),
        };
        let options = Self {
            timeout: number("TASK_STUCK_TIMEOUT_SECONDS", 300)?,
            max_attempts: number("TASK_MAX_ATTEMPTS", 3)?,
            limit: number("TASK_REAPER_BATCH", 100)?,
        };
        if !(1..=604800).contains(&options.timeout)
            || !(1..=100).contains(&options.max_attempts)
            || !(1..=100).contains(&options.limit)
        {
            return Err(Error::Invalid);
        }
        Ok(options)
    }
}
pub struct Outcome {
    pub task: AgentTask,
    pub resumed: bool,
    pub failed: bool,
}
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    let services = Services {
        database: &runtime.database,
        opa: &runtime.opa,
        roles: &runtime.roles,
    };
    let scope = match super::queue_runs::authorize(identity, &services, "tasks:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_recovery_request");
    }
    let options = match Options::from_environment() {
        Ok(v) => v,
        Err(_) => return failure(503, "invalid_recovery_configuration"),
    };
    let authorize = || {
        super::queue_runs::authorize(identity, &services, "tasks:write")
            .ok()
            .as_ref()
            == Some(&scope)
    };
    match sweep(runtime, &scope.0, now, &options, authorize) {
        Ok(report) => no_store(Response::json(
            if report.uncertain { 503 } else { 200 },
            &Value::Object(report.response()),
        )),
        Err(Error::Forbidden) => failure(403, "recovery_forbidden"),
        Err(_) => failure(503, "recovery_unavailable"),
    }
}
#[derive(Clone, Debug)]
pub struct Report {
    pub stats: Object,
    pub uncertain: bool,
    pub halted: bool,
    pub success: bool,
}
impl Report {
    pub fn response(&self) -> Object {
        Object::from([
            ("success".into(), Value::Bool(self.success)),
            ("uncertain".into(), Value::Bool(self.uncertain)),
            ("stats".into(), Value::Object(self.stats.clone())),
        ])
    }
}
pub fn sweep<A>(
    runtime: &Runtime<A>,
    tenant: &str,
    now: &Timestamp,
    options: &Options,
    authorize: impl Fn() -> bool,
) -> Result<Report, Error> {
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let candidates = candidates(&runtime.database, tenant, now, options)?;
    let (mut requeued, mut resumed, mut failed, mut notified, mut skipped) =
        (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
    let mut errors = Vec::new();
    let mut uncertain = false;
    let mut halted = false;
    for id in &candidates {
        match recover(&runtime.database, tenant, id, now, options, &authorize) {
            Ok(Some(outcome)) => {
                if outcome.failed {
                    failed += 1;
                } else {
                    requeued += 1;
                }
                if outcome.resumed {
                    resumed += 1;
                }
                let published = runtime.execution_publisher.publish(&outcome.task).is_ok();
                let delivered = if outcome.failed {
                    super::loop_completion::record(&runtime.database, tenant, &outcome.task, now)
                        .is_ok()
                } else {
                    super::dispatch_create::notify(runtime, tenant, &outcome.task).is_ok()
                };
                if published && delivered {
                    notified += 1;
                } else {
                    errors.push(Value::String(format!(
                        "{id}: notification_or_feedback_failed"
                    )));
                }
            }
            Ok(None) => skipped += 1,
            Err(e) => {
                errors.push(Value::String(format!("{id}: {e:?}")));
                if matches!(e, Error::OutcomeUnknown | Error::Forbidden) {
                    uncertain = matches!(e, Error::OutcomeUnknown);
                    halted = true;
                    break;
                }
            }
        }
    }
    let stats = Object::from([
        ("checked_at".into(), Value::String(now.isoformat())),
        ("tasks_checked".into(), (candidates.len() as u64).into()),
        ("tasks_requeued".into(), requeued.into()),
        ("tasks_resumed".into(), resumed.into()),
        ("tasks_failed".into(), failed.into()),
        ("tasks_notified".into(), notified.into()),
        ("tasks_skipped".into(), skipped.into()),
        ("errors".into(), Value::Array(errors.clone())),
    ]);
    Ok(Report {
        stats,
        uncertain,
        halted,
        success: errors.is_empty(),
    })
}
pub fn candidates(
    config: &Config,
    tenant: &str,
    now: &Timestamp,
    o: &Options,
) -> Result<Vec<String>, Error> {
    if tenant.is_empty()
        || !(1..=604800).contains(&o.timeout)
        || !(1..=100).contains(&o.max_attempts)
        || !(1..=100).contains(&o.limit)
    {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let result = rows(
        &mut c,
        include_str!("../../sql/stuck_recovery_candidates.sql"),
        &[
            Some(tenant),
            Some(&now.isoformat()),
            Some(&o.timeout.to_string()),
            Some(&o.limit.to_string()),
        ],
    )?
    .iter()
    .map(|r| text(r, "id")?.map(str::to_owned).ok_or(Error::Unavailable))
    .collect();
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    result
}
pub fn recover(
    config: &Config,
    tenant: &str,
    id: &str,
    now: &Timestamp,
    o: &Options,
    authorize: impl Fn() -> bool,
) -> Result<Option<Outcome>, Error> {
    if !authorize() {
        return Err(Error::Forbidden);
    }
    if !(1..=604800).contains(&o.timeout) || !(1..=100).contains(&o.max_attempts) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    // Match the worker->task lock order used by heartbeat/lease renewal.
    let observed = one(
        &mut c,
        "SELECT jsonb_build_object('worker_id',worker_id) FROM tasks WHERE id=$1 AND tenant_id=$2",
        &[Some(id), Some(tenant)],
    )?;
    let Some(observed) = observed else {
        return Ok(None);
    };
    if let Some(worker) = text(&observed, "worker_id")?
        && one(
            &mut c,
            "SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 FOR SHARE",
            &[Some(worker)],
        )?
        .is_none()
    {
        // Registration/deletion raced the initial task read. Re-observe on a
        // later sweep rather than treating this worker as abandoned.
        return Ok(None);
    }
    let Some(task) = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(id), Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    if text(&task, "worker_id")? != text(&observed, "worker_id")? {
        return Ok(None);
    }
    if matches!(text(&task, "status")?, Some("pending" | "assigned")) {
        return super::deadline_recovery::recover_locked(&mut c, &task, tenant, now, authorize);
    }
    let date = now.isoformat();
    if one(&mut c,"SELECT jsonb_build_object('eligible',true) FROM tasks t LEFT JOIN workers w ON w.worker_id=t.worker_id WHERE t.id=$1 AND t.tenant_id=$2 AND t.status='running' AND t.started_at<$3::timestamptz-make_interval(secs=>$4::integer) AND COALESCE(t.updated_at,t.started_at)<$3::timestamptz-make_interval(secs=>$4::integer) AND (w.worker_id IS NULL OR (w.tenant_id=$2 AND w.last_seen<$3::timestamptz-make_interval(secs=>$4::integer)))",&[Some(id),Some(tenant),Some(&date),Some(&o.timeout.to_string())])?.is_none(){return Ok(None);}
    let active = rows(
        &mut c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND status IN ('queued','running','needs_input') ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(id)],
    )?;
    if active.len() > 1
        || active
            .first()
            .is_some_and(|r| text(r, "status").ok().flatten() != Some("running"))
    {
        return Err(Error::Conflict);
    }
    let latest = one(
        &mut c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1 FOR UPDATE",
        &[Some(id)],
    )?;
    if let Some(run) = &latest {
        if text(run, "tenant_id")?.is_some_and(|t| t != tenant)
            || active.first().is_some_and(|r| r.get("id") != run.get("id"))
        {
            return Err(Error::Conflict);
        }
        if one(&mut c,"SELECT jsonb_build_object('live',true) FROM task_runs WHERE id=$1 AND status IN ('queued','running','needs_input') AND (lease_expires_at>$2::timestamptz OR last_heartbeat_at>$2::timestamptz-make_interval(secs=>$3::integer))",&[text(run,"id")?,Some(&date),Some(&o.timeout.to_string())])?.is_some(){return Ok(None);}
    }
    let mut metadata = match task.get("metadata") {
        Some(Value::Object(v)) => v.clone(),
        None | Some(Value::Null) => Object::new(),
        _ => return Err(Error::Invalid),
    };
    let attempts = match metadata.get("attempts") {
        None => 0,
        Some(Value::Number(n)) => n.as_str().parse::<u32>().map_err(|_| Error::Invalid)?,
        _ => return Err(Error::Invalid),
    };
    let failed = attempts >= o.max_attempts;
    let resumed = if failed {
        false
    } else {
        check_retry(&mut c, tenant, &task, &latest, &date)?
    };
    let run_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    if !failed {
        metadata.insert("attempts".into(), (attempts as u64 + 1).into());
        metadata.insert("last_stuck_at".into(), Value::String(date.clone()));
        metadata.insert(
            "stuck_reason".into(),
            Value::String("No progress detected".into()),
        );
        if let Some(run) = &latest {
            one(
                &mut c,
                include_str!("../../sql/manual_requeue_run.sql"),
                &[
                    Some(&run_id),
                    Some(id),
                    Some(tenant),
                    text(run, "id")?,
                    Some(&date),
                ],
            )?
            .ok_or(Error::Unavailable)?;
            if resumed {
                c.query("UPDATE task_runs n SET started_at=o.started_at,checkpoint=o.checkpoint,checkpoint_at=o.checkpoint_at,checkpoint_seq=o.checkpoint_seq,resume_attempt=LEAST(COALESCE(o.resume_attempt,0)::bigint+1,2147483647)::integer FROM task_runs o WHERE n.id=$1 AND o.id=$2",&[Some(&run_id),text(run,"id")?]).map_err(|_|Error::Unavailable)?;
            }
        } else {
            c.query("INSERT INTO task_runs(id,task_id,tenant_id,status,created_at,updated_at) VALUES($1,$2,$3,'queued',$4::timestamptz,$4::timestamptz)",&[Some(&run_id),Some(id),Some(tenant),Some(&date)]).map_err(|_|Error::Unavailable)?;
        }
    } else {
        metadata.insert("failed_at".into(), Value::String(date.clone()));
        metadata.insert(
            "failure_reason".into(),
            Value::String(format!("Max attempts ({}) exceeded", o.max_attempts)),
        );
    }
    let message = if failed {
        format!(
            "Failed: max attempts ({}) exceeded after repeated stuck detection",
            o.max_attempts
        )
    } else {
        format!(
            "Requeued: stuck for >{}s (attempt {}/{})",
            o.timeout,
            attempts + 1,
            o.max_attempts
        )
    };
    c.query("UPDATE task_runs SET status=$3,lease_owner=NULL,lease_expires_at=NULL,completed_at=$4::timestamptz,updated_at=$4::timestamptz,last_error=$5 WHERE task_id=$1 AND id<>$2 AND status IN ('queued','running','needs_input')",&[Some(id),Some(&run_id),Some(if failed{"failed"}else{"cancelled"}),Some(&date),Some(&message)]).map_err(|_|Error::Unavailable)?;
    if failed {
        // Legacy tasks can predate task_runs. Persist a terminal record so the
        // durable email worker can observe failure after this transaction commits.
        let email = latest
            .as_ref()
            .and_then(|r| r.get("notify_email"))
            .filter(|v| matches!(v, Value::String(s) if crate::notifications::email::address(s).is_ok()))
            .or_else(|| metadata.get("notify_email"))
            .and_then(|v| match v {
                Value::String(v) => Some(v.as_str()),
                _ => None,
            })
            .filter(|v| crate::notifications::email::address(v).is_ok());
        if let Some(run) = active.first() {
            // Failure is a new notification event. Invalidate any receipt for
            // an earlier needs-input event before allowing a fresh claim.
            c.query(
                include_str!("../../sql/recovery_failure_notification.sql"),
                &[text(run, "id")?, Some(tenant), email],
            )
            .map_err(|_| Error::Unavailable)?;
        } else {
            c.query(
            "INSERT INTO task_runs(id,task_id,tenant_id,status,notify_email,last_error,completed_at,created_at,updated_at) VALUES($1,$2,$3,'failed',$4,$5,$6::timestamptz,$6::timestamptz,$6::timestamptz)",
            &[Some(&run_id),Some(id),Some(tenant),email,Some(&message),Some(&date)],
        ).map_err(|_| Error::Unavailable)?;
        }
    }
    let changed=one(&mut c,"WITH t AS (UPDATE tasks SET status=$3,worker_id=NULL,started_at=CASE WHEN $3='pending' THEN NULL ELSE started_at END,completed_at=CASE WHEN $3='failed' THEN $6::timestamptz ELSE NULL END,retry_available_at=NULL,error=$4,metadata=$5::jsonb,updated_at=$6::timestamptz WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(t) FROM t",&[Some(id),Some(tenant),Some(if failed{"failed"}else{"pending"}),Some(&message),Some(&json::encode(&Value::Object(metadata))),Some(&date)])?.ok_or(Error::Unavailable)?;
    if failed {
        super::decision_audit::settle_task(&mut c, tenant, id)?;
    }
    let task = AgentTask::from_row(&changed, now).map_err(|_| Error::Unavailable)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(Outcome {
        task,
        resumed,
        failed,
    }))
}
fn check_retry(
    c: &mut Session,
    tenant: &str,
    task: &Object,
    latest: &Option<Object>,
    date: &str,
) -> Result<bool, Error> {
    if let Some(w) =
        text(task, "workspace_id")?.filter(|s| !matches!(*s, "" | "global" | "__pending__"))
    {
        one(c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR SHARE",&[Some(w),Some(tenant)])?.ok_or(Error::Forbidden)?;
        super::knative_cleanup::check_new_work(c, tenant, w)?;
    }
    let budget = one(
        c,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(tenant), Some(date)],
    )?
    .ok_or(Error::Forbidden)?;
    if budget.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    if let Some(run) = latest {
        if let Some(owner) = text(run, "user_id")? {
            one(
                c,
                "SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2",
                &[Some(owner), Some(tenant)],
            )?
            .ok_or(Error::Forbidden)?;
        }
        return Ok(one(c,"SELECT jsonb_build_object('resume',true) FROM task_runs WHERE id=$1 AND checkpoint IS NOT NULL AND started_at+make_interval(secs=>COALESCE(task_timeout_seconds,600))>$2::timestamptz",&[text(run,"id")?,Some(date)])?.is_some());
    }
    Ok(false)
}
