//! Terminal task/run updates fenced by the current worker lease.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    conversations::worker_sync::WorkerIdentity,
    execution::{AgentTask, store::Publisher},
    json::{self, Object, Value},
    retry::Policy,
    timestamp::Timestamp,
};

pub struct Completion<'a> {
    pub task: &'a str,
    pub run: &'a str,
    pub status: &'a str,
    pub result: Option<&'a str>,
    pub error: Option<&'a str>,
}

/// No publication occurs here. Callers may publish only the confirmed receipt.
/// A repeated completion conflicts; an uncertain commit must be reconciled by read.
pub fn finish(
    config: &Config,
    worker: &WorkerIdentity,
    completion: &Completion<'_>,
    now: &Timestamp,
) -> Result<Object, Error> {
    finish_committed(config, worker, completion, now, FinishOptions::default()).map(|(receipt, _)| receipt)
}

pub struct Published<E> {
    pub receipt: Object,
    pub publication: Result<(), E>,
    pub loop_feedback_failed: bool,
}

/// Publishes the exact committed task snapshot. Never re-read after commit:
/// a concurrent update must not change the completion event being delivered.
pub fn finish_and_publish<P: Publisher>(
    config: &Config,
    worker: &WorkerIdentity,
    completion: &Completion<'_>,
    now: &Timestamp,
    publisher: &P,
) -> Result<Published<P::Error>, Error> {
    let (receipt, task) = finish_committed(config, worker, completion, now, FinishOptions::default())?;
    let loop_feedback_failed =
        super::loop_completion::record(config, &worker.tenant, &task, now).is_err();
    Ok(Published {
        receipt,
        publication: publisher.publish(&task),
        loop_feedback_failed,
    })
}

/// Release with a reported session already synchronized into this workspace.
pub fn release_and_publish<P: Publisher>(
    config: &Config,
    worker: &WorkerIdentity,
    completion: &Completion<'_>,
    now: &Timestamp,
    policy: &Policy,
    session: Option<&str>,
    publisher: &P,
) -> Result<Published<P::Error>, Error> {
    let (receipt, task) = finish_committed(config, worker, completion, now, FinishOptions { retry_policy:Some(policy), session, ..Default::default() })?;
    let loop_feedback_failed =
        super::loop_completion::record(config, &worker.tenant, &task, now).is_err();
    Ok(Published {
        receipt,
        publication: publisher.publish(&task),
        loop_feedback_failed,
    })
}

pub struct Options<'a> {
    pub retry_policy: Option<&'a Policy>,
    pub session: Option<&'a str>,
    pub job_scopes: &'a [crate::task_jobs::Scope],
}

pub fn complete_and_publish<P: Publisher>(
    config: &Config, worker: &WorkerIdentity, completion: &Completion<'_>,
    now: &Timestamp, options: &Options<'_>, publisher: &P,
) -> Result<Published<P::Error>, Error> {
    let (receipt, task) = finish_committed(config, worker, completion, now,
        FinishOptions { retry_policy:options.retry_policy, session:options.session, job_scopes:options.job_scopes, cancellation_id:None })?;
    let loop_feedback_failed = super::loop_completion::record(config, &worker.tenant, &task, now).is_err();
    Ok(Published { receipt, publication: publisher.publish(&task), loop_feedback_failed })
}

#[derive(Default)]
struct FinishOptions<'a> {
    retry_policy: Option<&'a Policy>,
    session: Option<&'a str>,
    job_scopes: &'a [crate::task_jobs::Scope],
    cancellation_id: Option<&'a str>,
}

pub struct CancellationAck<'a> {
    pub task: &'a str,
    pub run: &'a str,
    pub cancellation_id: &'a str,
}
fn acknowledge_committed(config:&Config,worker:&WorkerIdentity,ack:&CancellationAck<'_>,now:&Timestamp)->Result<(Object,AgentTask),Error> {
    if ack.cancellation_id.is_empty() || ack.cancellation_id.len()>128 {return Err(Error::Invalid);}
    let completion=Completion{task:ack.task,run:ack.run,status:"cancelled",result:None,error:None};
    finish_committed(config,worker,&completion,now,FinishOptions{cancellation_id:Some(ack.cancellation_id),..Default::default()})
}
/// A worker may acknowledge a specific cancellation after its lease expires.
/// The request ID binds the acknowledgment to the recorded execution generation.
pub fn acknowledge_cancellation(config:&Config,worker:&WorkerIdentity,task:&str,run:&str,cancellation_id:&str,now:&Timestamp)->Result<Object,Error> {
    acknowledge_committed(config,worker,&CancellationAck{task,run,cancellation_id},now).map(|(receipt,_)|receipt)
}
pub fn acknowledge_cancellation_and_publish<P:Publisher>(config:&Config,worker:&WorkerIdentity,ack:&CancellationAck<'_>,now:&Timestamp,publisher:&P)->Result<Published<P::Error>,Error> {
    let (receipt,task)=acknowledge_committed(config,worker,ack,now)?;
    let loop_feedback_failed=super::loop_completion::record(config,&worker.tenant,&task,now).is_err();
    Ok(Published{receipt,publication:publisher.publish(&task),loop_feedback_failed})
}

fn finish_committed(
    config: &Config,
    worker: &WorkerIdentity,
    completion: &Completion<'_>,
    now: &Timestamp,
    options: FinishOptions<'_>,
) -> Result<(Object, AgentTask), Error> {
    let FinishOptions{retry_policy,session,job_scopes,cancellation_id}=options;
    if completion.task.is_empty()
        || completion.run.is_empty()
        || completion.task.len() > 1024
        || completion.run.len() > 1024
        || worker.id.is_empty()
        || worker.tenant.is_empty()
        || !matches!(completion.status, "completed" | "failed" | "cancelled")
        || completion.result.is_some_and(|v| v.len() > 1024 * 1024)
        || completion.error.is_some_and(|v| v.len() > 65536)
    {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect()
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    // Monitoring events serialize on this row. Acquire it before worker/task
    // locks, consistently with A2A admission and monitor writers.
    one(&mut connection,"SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",&[Some(&worker.tenant)])?.ok_or(Error::Forbidden)?;
    let registered = one(
        &mut connection,
        "SELECT to_jsonb(w) FROM workers w WHERE worker_id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(&worker.id), Some(&worker.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    if text(&registered, "status")? != Some("active") {
        return Err(Error::Forbidden);
    }
    let mut task = one(
        &mut connection,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(completion.task), Some(&worker.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    if text(&task, "worker_id")? != Some(worker.id.as_str()) {
        return Err(Error::Forbidden);
    }
    if text(&task, "status")? != Some("running") {
        return Err(Error::Conflict);
    }
    let session_metadata = if let Some(session) = session {
        let metadata = super::release_session::metadata(&mut connection, &task, worker, session)?;
        task.insert("metadata".into(), Value::Object(metadata.clone()));
        Some(json::encode(&Value::Object(metadata)))
    } else {
        None
    };
    let request = one(&mut connection,"SELECT to_jsonb(r) FROM execution_cancellation_requests r WHERE tenant_id=$1 AND run_id=$2 AND task_id=$4 AND worker_id=$3 AND acknowledged_at IS NULL AND resume_attempt=(SELECT COALESCE(resume_attempt,0) FROM task_runs WHERE id=$2)",&[Some(&worker.tenant),Some(completion.run),Some(&worker.id),Some(completion.task)])?;
    if let Some(id)=cancellation_id
        && (completion.status!="cancelled" || request.as_ref().map(|r|text(r,"id")).transpose()?.flatten()!=Some(id)) {
        return Err(Error::Conflict);
    }
    let cancellation=request.is_some();
    let retry = if cancellation { None } else if let Some(policy) = retry_policy {
        let metadata = match task.get("metadata") {
            Some(Value::Object(metadata)) => metadata.clone(),
            None | Some(Value::Null) => Object::new(),
            _ => return Err(Error::Invalid),
        };
        policy
            .plan(completion.status, completion.error, &metadata)
            .map_err(|_| Error::Invalid)?
    } else {
        None
    };
    let sync_board_ticket = retry.is_none();
    let now = now.isoformat();
    let followup = if completion.status == "completed" && !cancellation {
        super::post_clone::enqueue(&mut connection, worker, &task, &now, job_scopes)?
    } else { None };
    let mut receipt = one(
        &mut connection,
        include_str!("../../sql/finish_execution_run.sql"),
        &[
            Some(completion.run),
            Some(completion.task),
            Some(&worker.tenant),
            Some(&worker.id),
            Some(&now),
            Some(completion.status),
            completion.result,
            completion.error,
            Some(if cancellation_id.is_some() {"true"} else {"false"}),
        ],
    )?
    .ok_or(Error::Conflict)?;
    if cancellation {
        connection.query("UPDATE execution_cancellation_requests SET acknowledged_at=$4::timestamptz WHERE tenant_id=$1 AND run_id=$2 AND worker_id=$3 AND acknowledged_at IS NULL AND resume_attempt=(SELECT COALESCE(resume_attempt,0) FROM task_runs WHERE id=$2)", &[Some(&worker.tenant),Some(completion.run),Some(&worker.id),Some(&now)]).map_err(|_|Error::Unavailable)?;
    }
    if let Some(retry) = retry {
        let metadata = json::encode(&Value::Object(retry.metadata));
        let delay = retry.delay_seconds.to_string();
        let result = connection
            .query(
                include_str!("../../sql/requeue_execution_task.sql"),
                &[
                    Some(completion.task),
                    Some(&worker.tenant),
                    Some(&now),
                    Some(&metadata),
                    Some(&delay),
                ],
            )
            .map_err(|_| Error::Unavailable)?;
        if result.command != "UPDATE 1"
            || result.transaction != Transaction::InTransaction
            || result.rows.len() != 1
            || result.rows[0].len() != 1
        {
            return Err(Error::Unavailable);
        }
        let raw = result.rows[0][0].as_deref().ok_or(Error::Unavailable)?;
        let Value::Object(fields) = json::parse(raw).map_err(|_| Error::Unavailable)? else {
            return Err(Error::Unavailable);
        };
        receipt.insert(
            "retry_available_at".into(),
            fields
                .get("retry_available_at")
                .ok_or(Error::Unavailable)?
                .clone(),
        );
        receipt.insert("requeued".into(), Value::Bool(true));
        receipt.insert("task_status".into(), Value::String("pending".into()));
    } else {
        // Legacy task producers store this destination in metadata. Persist it
        // with terminal completion so the durable notification worker can pick
        // it up after a crash; never send mail while holding execution locks.
        let email = task.get("metadata")
            .and_then(|value| match value { Value::Object(meta) => meta.get("notify_email"), _ => None })
            .and_then(|value| match value { Value::String(email) => Some(email.as_str()), _ => None })
            .filter(|email| crate::notifications::email::address(email).is_ok());
        if matches!(completion.status, "completed" | "failed")
            && let Some(email) = email
        {
            one(&mut connection,
                "WITH changed AS (UPDATE task_runs SET notify_email=COALESCE(NULLIF(notify_email,''),$4),notification_status=COALESCE(notification_status,'none') WHERE id=$1 AND task_id=$2 AND tenant_id=$3 RETURNING id) SELECT to_jsonb(changed) FROM changed",
                &[Some(completion.run),Some(completion.task),Some(&worker.tenant),Some(email)])?
                .ok_or(Error::Unavailable)?;
        }
        let updated = connection.query("UPDATE tasks SET status=$3,result=$4,error=$5,completed_at=$6::timestamptz,updated_at=$6::timestamptz,metadata=COALESCE($7::jsonb,metadata) WHERE id=$1 AND tenant_id=$2", &[
        Some(completion.task), Some(&worker.tenant), Some(completion.status), completion.result, completion.error, Some(&now), session_metadata.as_deref(),
    ]).map_err(|_| Error::Unavailable)?;
        if updated.command != "UPDATE 1" || updated.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        super::prd_completion::record(&mut connection,&task,completion.status,completion.result,&now)?;
        if completion.status == "completed" {
            one(&mut connection,include_str!("../../sql/monitor_a2a_completion.sql"),&[
                Some(completion.task),Some(&worker.tenant),Some(completion.run),Some(&worker.id),Some(&now),
            ])?.ok_or(Error::Unavailable)?;
        }

        if retry_policy.is_some() {
            receipt.insert("requeued".into(), Value::Bool(false));
        }
    }
    if let Some(id) = followup {
        one(&mut connection,"WITH changed AS (UPDATE tasks SET metadata=COALESCE(metadata,'{}'::jsonb) || jsonb_build_object('post_clone_followup_task_id',$3::text) WHERE id=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(completion.task),Some(&worker.tenant),Some(&id)])?.ok_or(Error::Unavailable)?;
        receipt.insert("post_clone_followup_task_id".into(), Value::String(id));
    }
    let row = one(
        &mut connection,
        crate::execution::read::GET_SQL,
        &[Some(&worker.tenant), Some(completion.task)],
    )?
    .ok_or(Error::Unavailable)?;
    let created = Timestamp::from_value(row.get("created_at").ok_or(Error::Unavailable)?)
        .map_err(|_| Error::Unavailable)?;
    let task = AgentTask::from_row(&row, &created).map_err(|_| Error::Unavailable)?;
    super::decision_audit::settle_task(&mut connection, &worker.tenant, completion.task)?;
    if sync_board_ticket && super::board_reaper::task_sync::is_terminal_task_status(completion.status) {
        super::board_reaper::task_sync::sync_terminal_task(
            &mut connection, &worker.tenant, completion.task, completion.status,
            completion.result.or(completion.error),
        )?;
    }
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    if let Some(board_id) = row.get("metadata").and_then(|metadata| match metadata { Value::Object(fields) => fields.get("board"), _ => None }).and_then(|board| match board {
        Value::Object(fields) => fields.get("board_id"), _ => None,
    }).and_then(|value| match value { Value::String(id) => Some(id.as_str()), _ => None }) {
        super::board_events_http::publish::broadcast_recent(config, &worker.tenant, board_id);
    }
    Ok((receipt, task))
}