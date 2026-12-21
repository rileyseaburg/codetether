//! Durable dispatch state. Caller authorizes this exact scope before every call.
//! Admission is composed with task creation in the same database transaction.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    json::{self, Object, Value},
    knative_event::Event,
};
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub tenant: &'a str,
    pub user: &'a str,
    pub key: &'a str,
}
impl Scope<'_> {
    fn valid(&self) -> bool {
        [self.tenant, self.user, self.key]
            .iter()
            .all(|s| valid(s, 512))
    }
}
fn valid(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}
#[derive(Debug, PartialEq)]
pub enum State {
    Prepared,
    Sending,
    Unknown,
    Accepted(Object),
    Queued(Object),
}
pub struct Plan<'a> {
    pub scope: Scope<'a>,
    pub task_id: &'a str,
    pub intent: &'a Object,
    pub event: &'a Event,
    pub broker_target: Option<&'a str>,
}
pub struct Admission {
    pub inserted: bool,
    pub task_id: String,
    pub event_id: String,
    pub state: State,
}
/// Exact serialized event returned by the successful send claim. It must not be rebuilt.
pub struct Delivery {
    pub task_id: String,
    pub event_id: String,
    pub body: String,
    pub target: String,
}
fn state(row: &Object) -> Result<State, Error> {
    Ok(match text(row, "phase")?.ok_or(Error::Unavailable)? {
        "prepared" => State::Prepared,
        "sending" => State::Sending,
        "unknown" => State::Unknown,
        phase @ ("accepted" | "queued") => {
            let Some(Value::Object(r)) = row.get("response") else {
                return Err(Error::Unavailable);
            };
            if phase == "accepted" {
                State::Accepted(r.clone())
            } else {
                State::Queued(r.clone())
            }
        }
        _ => return Err(Error::Unavailable),
    })
}
/// No COMMIT here. On any error caller must roll back the whole admission.
/// Probes transaction state before writing, so accidental autocommit is rejected.
pub fn admit(c: &mut Session, plan: Plan<'_>) -> Result<Admission, Error> {
    let Plan {
        scope,
        task_id,
        intent,
        event,
        broker_target,
    } = plan;
    if !scope.valid() || !valid(task_id, 512) || broker_target.is_some_and(|s| !valid(s, 2048)) {
        return Err(Error::Invalid);
    }
    one(c, "SELECT jsonb_build_object('transaction',true)", &[])?;
    let intent = json::encode(&Value::Object(intent.clone()));
    if intent.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let Value::Object(envelope) = json::parse(event.body()).map_err(|_| Error::Invalid)? else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(data)) = envelope.get("data") else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(metadata)) = data.get("metadata") else {
        return Err(Error::Invalid);
    };
    if text(data, "task_id")? != Some(task_id)
        || text(metadata, "tenant_id")? != Some(scope.tenant)
        || text(metadata, "user_id")? != Some(scope.user)
    {
        return Err(Error::Invalid);
    }
    let timeout = json::encode(data.get("task_timeout_seconds").ok_or(Error::Invalid)?);
    let backend = if broker_target.is_some() {
        "broker"
    } else {
        "queue"
    };
    let inserted=c.query("INSERT INTO dispatch_operations(tenant_id,user_id,operation_key,task_id,event_id,intent,event_body,target,backend,task_timeout_seconds) VALUES($1,$2,$3,$4,$5,$6::jsonb,$7,$8,$9,$10::integer) ON CONFLICT(tenant_id,user_id,operation_key) DO NOTHING",&[Some(scope.tenant),Some(scope.user),Some(scope.key),Some(task_id),Some(event.id()),Some(&intent),Some(event.body()),broker_target,Some(backend),Some(&timeout)]).map_err(|_|Error::Unavailable)?;
    if inserted.transaction != Transaction::InTransaction
        || !matches!(inserted.command.as_str(), "INSERT 0 1" | "INSERT 0 0")
    {
        return Err(Error::Unavailable);
    }
    let row=one(c,"SELECT to_jsonb(o) FROM dispatch_operations o WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 FOR UPDATE",&[Some(scope.tenant),Some(scope.user),Some(scope.key)])?.ok_or(Error::Unavailable)?;
    if row.get("intent") != Some(&json::parse(&intent).map_err(|_| Error::Invalid)?)
        || text(&row, "backend")? != Some(backend)
        || text(&row, "target")? != broker_target
    {
        return Err(Error::Conflict);
    }
    Ok(Admission {
        inserted: inserted.command == "INSERT 0 1",
        task_id: text(&row, "task_id")?.ok_or(Error::Unavailable)?.into(),
        event_id: text(&row, "event_id")?.ok_or(Error::Unavailable)?.into(),
        state: state(&row)?,
    })
}
pub fn inspect(config: &Config, scope: Scope<'_>) -> Result<Option<State>, Error> {
    if !scope.valid() {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row = one(
        &mut c,
        "SELECT to_jsonb(o) FROM dispatch_operations o WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3",
        &[Some(scope.tenant), Some(scope.user), Some(scope.key)],
    )?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    row.map(|r| state(&r)).transpose()
}
/// Exactly one caller receives permission to send. A lost COMMIT reply grants none.
pub fn claim_send(config: &Config, scope: Scope<'_>) -> Result<Delivery, Error> {
    if !scope.valid() {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    super::tenant_stop::admit(&mut c, scope.tenant)?;
    let row=one(&mut c,"WITH changed AS (UPDATE dispatch_operations SET phase='sending',updated_at=NOW() WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 AND backend='broker' AND phase='prepared' AND EXISTS(SELECT 1 FROM tasks t WHERE t.id=dispatch_operations.task_id AND t.tenant_id=dispatch_operations.tenant_id AND t.status='pending') RETURNING *) SELECT to_jsonb(changed) FROM changed",&[Some(scope.tenant),Some(scope.user),Some(scope.key)])?.ok_or(Error::Conflict)?;
    let delivery = Delivery {
        task_id: text(&row, "task_id")?.ok_or(Error::Unavailable)?.into(),
        event_id: text(&row, "event_id")?.ok_or(Error::Unavailable)?.into(),
        body: text(&row, "event_body")?.ok_or(Error::Unavailable)?.into(),
        target: text(&row, "target")?.ok_or(Error::Unavailable)?.into(),
    };
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(delivery)
}
fn response(r: &Object) -> Result<String, Error> {
    let encoded = json::encode(&Value::Object(r.clone()));
    if encoded.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    Ok(encoded)
}
/// Compose queue completion with INSERT task_runs; neither can commit alone.
pub fn queued(c: &mut Session, scope: Scope<'_>, result: &Object) -> Result<(), Error> {
    if !scope.valid() {
        return Err(Error::Invalid);
    }
    one(c, "SELECT jsonb_build_object('transaction',true)", &[])?;
    let body = response(result)?;
    let row = one(
        c,
        "WITH changed AS (UPDATE dispatch_operations o SET phase='queued',response=$4::jsonb,updated_at=NOW() WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 AND phase='prepared' AND backend='queue' AND task_id=($4::jsonb->>'task_id') AND EXISTS(SELECT 1 FROM tasks t JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=o.task_id AND t.tenant_id=o.tenant_id AND r.user_id=o.user_id AND r.status='queued') RETURNING task_id) SELECT to_jsonb(changed) FROM changed",
        &[
            Some(scope.tenant),
            Some(scope.user),
            Some(scope.key),
            Some(&body),
        ],
    )?;
    if row.is_none() {
        return Err(Error::Conflict);
    }
    Ok(())
}
pub fn accepted(
    config: &Config,
    scope: Scope<'_>,
    status: u16,
    result: &Object,
) -> Result<(), Error> {
    if !scope.valid() || !(200..300).contains(&status) {
        return Err(Error::Invalid);
    }
    let body = response(result)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    let r=c.query("UPDATE dispatch_operations SET phase='accepted',broker_status=$4::integer,response=$5::jsonb,updated_at=NOW() WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 AND phase='sending' AND backend='broker' AND task_id=($5::jsonb->>'task_id') AND event_id=($5::jsonb->>'event_id')",&[Some(scope.tenant),Some(scope.user),Some(scope.key),Some(&status.to_string()),Some(&body)]).map_err(|_|Error::OutcomeUnknown)?;
    if r.command != "UPDATE 1" || r.transaction != Transaction::Idle {
        return Err(Error::Conflict);
    }
    Ok(())
}
pub fn unknown(config: &Config, scope: Scope<'_>) -> Result<(), Error> {
    if !scope.valid() {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    let r=c.query("UPDATE dispatch_operations SET phase='unknown',updated_at=NOW() WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 AND phase='sending'",&[Some(scope.tenant),Some(scope.user),Some(scope.key)]).map_err(|_|Error::OutcomeUnknown)?;
    if r.command != "UPDATE 1" || r.transaction != Transaction::Idle {
        return Err(Error::Conflict);
    }
    Ok(())
}
