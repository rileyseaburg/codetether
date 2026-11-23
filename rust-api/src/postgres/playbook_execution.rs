//! Execute an admitted playbook once, with durable per-action attempts.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    loop_http::Services,
    usage::Config,
};
use crate::{
    json::{self, Object, Value},
    marketing::{self, Executor, Failure, Step},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};

pub(super) fn authorize(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
) -> Result<(String, String), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(
        &user,
        "admin:access",
        &Object::from([
            ("tenant_id".into(), Value::Null),
            ("type".into(), Value::String("marketing_playbook".into())),
        ]),
        services.roles,
    )
    .map_err(|_| Error::Forbidden)?;
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Err(Error::Forbidden),
        Err(_) => return Err(Error::Unavailable),
    }
    Ok((
        text(&user, "tenant_id")?.ok_or(Error::Forbidden)?.into(),
        text(&user, "user_id")?.ok_or(Error::Forbidden)?.into(),
    ))
}
fn begin(config: &Config) -> Result<Session, Error> {
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    if conn
        .batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?
        != Transaction::InTransaction
    {
        return Err(Error::Unavailable);
    }
    Ok(conn)
}
fn now() -> Result<String, Error> {
    Timestamp::now_naive_utc()
        .map(|t| t.isoformat())
        .map_err(|_| Error::Unavailable)
}
fn commit(conn: &mut Session) -> Result<(), Error> {
    command(conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}

/// A running/finished run cannot be restarted through this entry point. The
/// original actor must retain global access, checked again before every action.
pub fn run(
    services: Services<'_>,
    identity: &impl IdentityVerifier,
    id: &str,
    executor: &mut impl Executor,
) -> Result<Value, Error> {
    if id.is_empty() || id.len() > 128 {
        return Err(Error::Invalid);
    }
    let actor = authorize(&services, identity)?;
    let mut conn = begin(services.database)?;
    let row=one(&mut conn,"WITH claimed AS (UPDATE marketing_playbook_runs SET status='running' WHERE id=$1 AND status='admitted' AND actor_tenant_id=$2 AND actor_user_id=$3 RETURNING *) SELECT to_jsonb(claimed) FROM claimed",&[Some(id),Some(&actor.0),Some(&actor.1)])?.ok_or(Error::Conflict)?;
    let playbook = text(&row, "playbook")?.ok_or(Error::Unavailable)?;
    if marketing::steps(playbook).is_none() {
        return Err(Error::Invalid);
    }
    commit(&mut conn)?;
    drop(conn);
    let execution = marketing::execute(
        playbook,
        &mut Durable {
            services: &services,
            identity,
            actor: &actor,
            id,
            executor,
        },
    )
    .ok_or(Error::Invalid)?;
    let success = execution.failed == 0 && !execution.halted;
    let finished = now().map_err(|_| Error::OutcomeUnknown)?;
    let result = Value::Object(Object::from([
        ("id".into(), Value::String(id.into())),
        ("playbook".into(), Value::String(playbook.into())),
        (
            "trigger_data".into(),
            row.get("trigger_data").cloned().unwrap_or(Value::Null),
        ),
        (
            "started_at".into(),
            row.get("started_at").cloned().unwrap_or(Value::Null),
        ),
        ("completed_at".into(), Value::String(finished.clone())),
        (
            "steps_completed".into(),
            Value::from(u64::from(execution.completed)),
        ),
        (
            "steps_failed".into(),
            Value::from(u64::from(execution.failed)),
        ),
        ("step_results".into(), Value::Array(execution.results)),
        ("success".into(), Value::Bool(success)),
        ("halted".into(), Value::Bool(execution.halted)),
    ]));
    let state = if execution.halted {
        "unknown"
    } else if success {
        "completed"
    } else {
        "failed"
    };
    // Recording completion does not initiate new external work, even if a step
    // stopped because its actor lost access. Preserve that outcome for audit.
    let finish = (|| {
        let mut conn = begin(services.database)?;
        let encoded = json::encode(&result);
        one(&mut conn,"WITH changed AS (UPDATE marketing_playbook_runs SET status=$2,result=$3::jsonb,completed_at=$4::timestamptz WHERE id=$1 AND status='running' RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(id),Some(state),Some(&encoded),Some(&finished)])?.ok_or(Error::Conflict)?;
        let audit = format!("playbook-finish:{id}");
        one(&mut conn,"WITH added AS (INSERT INTO autonomous_decisions(id,tenant_id,user_id,source,decision_type,description,decision_data,outcome,created_at) VALUES ($1,$2,$3,'marketing_orchestrator','playbook_completed','Marketing playbook finished',$4::jsonb,$5,$6::timestamptz) RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(&audit),Some(&actor.0),Some(&actor.1),Some(&encoded),Some(if success{"success"}else{"failed"}),Some(&finished)])?.ok_or(Error::Unavailable)?;
        commit(&mut conn)
    })();
    finish.map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
struct Durable<'a, 'b, I, E> {
    services: &'a Services<'b>,
    identity: &'a I,
    actor: &'a (String, String),
    id: &'a str,
    executor: &'a mut E,
}
impl<I: IdentityVerifier, E: Executor> Executor for Durable<'_, '_, I, E> {
    fn execute(&mut self, step: &Step) -> Result<Value, Failure> {
        let prepare = (|| {
            if authorize(self.services, self.identity)? != *self.actor {
                return Err(Error::Forbidden);
            }
            let mut conn = begin(self.services.database)?;
            let time = now()?;
            one(&mut conn,"WITH added AS (INSERT INTO marketing_playbook_steps(run_id,step_name,action,status,started_at) VALUES ($1,$2,$3,'started',$4::timestamptz) RETURNING run_id) SELECT to_jsonb(added) FROM added",&[Some(self.id),Some(step.name),Some(step.action.name()),Some(&time)])?.ok_or(Error::Unavailable)?;
            commit(&mut conn)
        })();
        if prepare.is_err() {
            return Err(Failure::Unknown("step_admission_failed".into()));
        }
        // No network calls occur before the durable attempt has committed.
        let mut outcome = self.executor.execute(step);
        if match &outcome {
            Ok(v) => json::encode(v).len() > 200_000,
            Err(Failure::Rejected(s) | Failure::Unknown(s)) => s.len() > 4096,
        } {
            outcome = Err(Failure::Unknown("step_result_too_large".into()));
        }
        let (state, data) = match &outcome {
            Ok(v) => ("success", v.clone()),
            Err(Failure::Rejected(e)) => ("rejected", Value::String(e.clone())),
            Err(Failure::Unknown(e)) => ("unknown", Value::String(e.clone())),
        };
        let finish = (|| {
            let mut conn = begin(self.services.database)?;
            let data = json::encode(&data);
            let time = now()?;
            one(&mut conn,"WITH changed AS (UPDATE marketing_playbook_steps SET status=$3,result=$4::jsonb,completed_at=$5::timestamptz WHERE run_id=$1 AND step_name=$2 AND status='started' RETURNING run_id) SELECT to_jsonb(changed) FROM changed",&[Some(self.id),Some(step.name),Some(state),Some(&data),Some(&time)])?.ok_or(Error::Unavailable)?;
            commit(&mut conn)
        })();
        if finish.is_err() {
            return Err(Failure::Unknown("step_completion_uncertain".into()));
        }
        outcome
    }
}
