//! Durable global marketing cycle admission, weekly reservations and action audit.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    loop_http::Services,
    playbook_execution::authorize,
};
use crate::{
    json::{self, Object, Value},
    marketing::{self, Action, Executor, Failure, Step},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
fn begin(services: &Services<'_>) -> Result<Session, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    if c.batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?
        != Transaction::InTransaction
    {
        return Err(Error::Unavailable);
    }
    Ok(c)
}
fn commit(c: &mut Session) -> Result<(), Error> {
    command(c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
fn quota(c: &mut Session, now: &str) -> Result<u32, Error> {
    one(
        c,
        "WITH added AS (INSERT INTO marketing_automation_quota(singleton,week_start) VALUES(true,$1::timestamptz) ON CONFLICT DO NOTHING RETURNING singleton) SELECT to_jsonb(added) FROM added",
        &[Some(now)],
    )?;
    one(
        c,
        "SELECT to_jsonb(q) FROM marketing_automation_quota q WHERE singleton FOR UPDATE",
        &[],
    )?
    .ok_or(Error::Unavailable)?;
    let row=one(c,"WITH updated AS (UPDATE marketing_automation_quota SET reserved=CASE WHEN $1::timestamptz>=week_start+INTERVAL '7 days' THEN 0 ELSE reserved END,week_start=CASE WHEN $1::timestamptz>=week_start+INTERVAL '7 days' THEN $1::timestamptz ELSE week_start END WHERE singleton RETURNING reserved) SELECT to_jsonb(updated) FROM updated",&[Some(now)])?.ok_or(Error::Unavailable)?;
    match row.get("reserved") {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Unavailable),
        _ => Err(Error::Unavailable),
    }
}
/// One global cycle may execute at a time. Interrupted or uncertain runs block
/// admission until reconciled; a new ID does not bypass this barrier.
pub fn run(
    services: Services<'_>,
    identity: &impl IdentityVerifier,
    id: &str,
    maximum: u32,
    now: &Timestamp,
    executor: &mut impl Executor,
) -> Result<Value, Error> {
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) || maximum > 1000 {
        return Err(Error::Invalid);
    }
    let owner = authorize(&services, identity)?;
    let time = now.isoformat();
    let mut c = begin(&services)?;
    let used = quota(&mut c, &time)?;
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM marketing_automation_runs WHERE status IN ('running','unknown') OR id=$1 LIMIT 1",&[Some(id)])?.is_some(){return Err(Error::Conflict);}
    one(&mut c,"WITH added AS (INSERT INTO marketing_automation_runs(id,tenant_id,actor_id,started_at,status) VALUES($1,$2,$3,$4::timestamptz,'running') RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(id),Some(&owner.0),Some(&owner.1),Some(&time)])?.ok_or(Error::Unavailable)?;
    commit(&mut c)?;
    drop(c);
    let cycle = marketing::automation::cycle(
        &mut Durable {
            services: &services,
            identity,
            owner: &owner,
            id,
            maximum,
            executor,
        },
        used,
        maximum,
    );
    let status = if cycle.halted {
        "unknown"
    } else if cycle.failures.is_empty() {
        "completed"
    } else {
        "failed"
    };
    let result = Value::Object(Object::from([
        (
            "report".into(),
            cycle.report.map(Value::Object).unwrap_or(Value::Null),
        ),
        (
            "sync".into(),
            cycle.sync.map(Value::Object).unwrap_or(Value::Null),
        ),
        (
            "low_roas_event".into(),
            cycle.low_roas.map(Value::Object).unwrap_or(Value::Null),
        ),
        ("video".into(), cycle.video.unwrap_or(Value::Null)),
        ("status".into(), Value::String(status.into())),
    ]));
    let mut c = begin(&services)?;
    let data = json::encode(&result);
    one(&mut c,"WITH updated AS (UPDATE marketing_automation_runs SET status=$2,result=$3::jsonb,completed_at=now() WHERE id=$1 AND status='running' RETURNING id) SELECT to_jsonb(updated) FROM updated",&[Some(id),Some(status),Some(&data)])?.ok_or(Error::Conflict)?;
    commit(&mut c)?;
    Ok(result)
}
struct Durable<'a, 'b, I, E> {
    services: &'a Services<'b>,
    identity: &'a I,
    owner: &'a (String, String),
    id: &'a str,
    maximum: u32,
    executor: &'a mut E,
}
impl<I: IdentityVerifier, E: Executor> Executor for Durable<'_, '_, I, E> {
    fn execute(&mut self, step: &Step) -> Result<Value, Failure> {
        let prepare = (|| {
            if authorize(self.services, self.identity)? != *self.owner {
                return Err(Error::Forbidden);
            }
            let mut c = begin(self.services)?;
            let now = Timestamp::now_naive_utc()
                .map_err(|_| Error::Unavailable)?
                .isoformat();
            let used = quota(&mut c, &now)?;
            let row=one(&mut c,"SELECT to_jsonb(r) FROM marketing_automation_runs r WHERE id=$1 AND status='running' FOR UPDATE",&[Some(self.id)])?.ok_or(Error::Conflict)?;
            if text(&row, "tenant_id")? != Some(self.owner.0.as_str())
                || text(&row, "actor_id")? != Some(self.owner.1.as_str())
            {
                return Err(Error::Forbidden);
            }
            if matches!(step.action, Action::GenerateVideo { .. }) {
                if used >= self.maximum {
                    return Err(Error::Conflict);
                }
                one(&mut c,"WITH changed AS (UPDATE marketing_automation_quota SET reserved=reserved+1 WHERE singleton RETURNING reserved) SELECT to_jsonb(changed) FROM changed",&[])?.ok_or(Error::Unavailable)?;
            }
            one(&mut c,"WITH added AS (INSERT INTO marketing_automation_actions(run_id,action,status,started_at) VALUES($1,$2,'started',$3::timestamptz) RETURNING run_id) SELECT to_jsonb(added) FROM added",&[Some(self.id),Some(step.action.name()),Some(&now)])?.ok_or(Error::Unavailable)?;
            commit(&mut c)
        })();
        if prepare.is_err() {
            return Err(Failure::Unknown("automation_admission_failed".into()));
        }
        // Recheck after the committed reservation, immediately before external I/O.
        if authorize(self.services, self.identity).ok().as_ref() != Some(self.owner) {
            return Err(Failure::Unknown("automation_authorization_changed".into()));
        }
        let mut outcome = self.executor.execute(step);
        if match &outcome {
            Ok(v) => json::encode(v).len() > 200000,
            Err(Failure::Unknown(s) | Failure::Rejected(s)) => s.len() > 4096,
        } {
            outcome = Err(Failure::Unknown("automation_result_too_large".into()));
        }
        let (status, data) = match &outcome {
            Ok(v) => ("success", v.clone()),
            Err(Failure::Rejected(s)) => ("rejected", Value::String(s.clone())),
            Err(Failure::Unknown(s)) => ("unknown", Value::String(s.clone())),
        };
        let finish = (|| {
            let mut c = begin(self.services)?;
            let data = json::encode(&data);
            one(&mut c,"WITH updated AS (UPDATE marketing_automation_actions SET status=$3,result=$4::jsonb,completed_at=now() WHERE run_id=$1 AND action=$2 AND status='started' RETURNING run_id) SELECT to_jsonb(updated) FROM updated",&[Some(self.id),Some(step.action.name()),Some(status),Some(&data)])?.ok_or(Error::Conflict)?;
            let audit = format!("automation:{}:{}", self.id, step.action.name());
            let decision_type = match (step.action, status == "success") {
                (Action::FetchReport, true) => "report_fetched",
                (Action::FetchReport, false) => "report_fetch_failed",
                (Action::AdSync { .. }, true) => "ad_sync_complete",
                (Action::AdSync { .. }, false) => "ad_sync_failed",
                (Action::GenerateVideo { .. }, true) => "video_generated",
                (Action::GenerateVideo { .. }, false) => "video_generation_failed",
                _ => step.action.name(),
            };
            one(&mut c,"WITH added AS (INSERT INTO autonomous_decisions(id,tenant_id,user_id,source,decision_type,description,decision_data,outcome) VALUES($1,$2,$3,'marketing_automation',$4,'Marketing automation action',$5::jsonb,$6) RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(&audit),Some(&self.owner.0),Some(&self.owner.1),Some(decision_type),Some(&data),Some(if status=="success"{"success"}else{"failed"})])?.ok_or(Error::Unavailable)?;
            commit(&mut c)
        })();
        if finish.is_err() {
            return Err(Failure::Unknown("automation_completion_uncertain".into()));
        }
        outcome
    }
}
