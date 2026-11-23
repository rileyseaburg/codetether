//! Durable single-attempt marketing mutations. No network I/O occurs here.
//! Authorize the configured tenant/account before admission and activation.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{
    ids::Uuid,
    json::{self, Object, Value},
    marketing::spotless::{
        self, Gateway, Plan,
        execute::{Outcome, activation_request},
    },
};
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub tenant: &'a str,
    pub user: &'a str,
    pub key: &'a str,
}
pub struct Receipt {
    tenant: String,
    user: String,
    key: String,
    attempt: String,
    plan: Plan,
}
pub enum Admission {
    Started(Receipt),
    Existing(Object),
}
fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}
fn encoded(v: &Value) -> Result<String, Error> {
    let s = json::encode(v);
    if s.len() > 1024 * 1024 {
        Err(Error::Invalid)
    } else {
        Ok(s)
    }
}
fn request(p: &Plan) -> Value {
    Value::Object(Object::from([
        (
            "gateway".into(),
            Value::String(
                match p.gateway {
                    Gateway::Orpc => "orpc",
                    Gateway::Rust => "rust",
                }
                .into(),
            ),
        ),
        ("method".into(), Value::String(p.method.into())),
        ("path".into(), Value::String(p.path.clone())),
        ("body".into(), Value::Object(p.body.clone())),
        ("activate".into(), Value::Bool(p.activate_on_success)),
    ]))
}
/// A replay never receives a receipt and therefore cannot send another request.
pub fn admit(
    config: &Config,
    scope: Scope<'_>,
    account: &str,
    tool: &str,
    args: &Object,
    mut authorize: impl FnMut() -> bool,
) -> Result<Admission, Error> {
    if ![scope.tenant, scope.user, scope.key, account, tool]
        .iter()
        .all(|s| valid(s))
    {
        return Err(Error::Invalid);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    if spotless::access::permission(tool) != Ok("admin:access") {
        return Err(Error::Invalid);
    }
    let plan = spotless::plan(tool, args).map_err(|_| Error::Invalid)?;
    let intent = request(&plan);
    let data = encoded(&intent)?;
    let attempt = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let inserted=one(&mut c,"WITH added AS (INSERT INTO spotless_operations(tenant_id,user_id,operation_key,account_id,tool_name,request,attempt_id,phase) VALUES($1,$2,$3,$4,$5,$6::jsonb,$7::uuid,'initial_started') ON CONFLICT DO NOTHING RETURNING attempt_id) SELECT to_jsonb(added) FROM added",&[Some(scope.tenant),Some(scope.user),Some(scope.key),Some(account),Some(tool),Some(&data),Some(&attempt)])?.is_some();
    // JSONB equality normalizes key order and equivalent numeric spellings.
    let row=one(&mut c,"SELECT to_jsonb(o)-'attempt_id' FROM spotless_operations o WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 AND account_id=$4 AND tool_name=$5 AND request=$6::jsonb FOR UPDATE",&[Some(scope.tenant),Some(scope.user),Some(scope.key),Some(account),Some(tool),Some(&data)])?.ok_or(Error::Conflict)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    if inserted {
        Ok(Admission::Started(Receipt {
            tenant: scope.tenant.into(),
            user: scope.user.into(),
            key: scope.key.into(),
            attempt,
            plan,
        }))
    } else {
        Ok(Admission::Existing(row))
    }
}
/// Persist the initial result before any activation can be admitted. A failed
/// write leaves the operation uncertain; callers must not resend the mutation.
pub fn record_initial(config: &Config, r: &Receipt, outcome: &Outcome) -> Result<(), Error> {
    let data = encoded(&outcome.to_value())?;
    let activation = activation_request(&r.plan, outcome)
        .map(|p| encoded(&request(&p)))
        .transpose()?;
    let phase = if activation.is_some() {
        "activation_ready"
    } else {
        "completed"
    };
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"WITH changed AS (UPDATE spotless_operations SET initial_outcome=$5::jsonb,activation_request=$6::jsonb,phase=$7,updated_at=clock_timestamp() WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 AND attempt_id=$4::uuid AND phase='initial_started' RETURNING operation_key) SELECT to_jsonb(changed) FROM changed",&[Some(&r.tenant),Some(&r.user),Some(&r.key),Some(&r.attempt),Some(&data),activation.as_deref(),Some(phase)])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
/// Only the original executor may advance to activation, and only once.
pub fn begin_activation(
    config: &Config,
    r: &Receipt,
    initial: &Outcome,
    mut authorize: impl FnMut() -> bool,
) -> Result<Plan, Error> {
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let plan = activation_request(&r.plan, initial).ok_or(Error::Invalid)?;
    let data = encoded(&request(&plan))?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"WITH changed AS (UPDATE spotless_operations SET phase='activation_started',updated_at=clock_timestamp() WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 AND attempt_id=$4::uuid AND phase='activation_ready' AND activation_request=$5::jsonb RETURNING operation_key) SELECT to_jsonb(changed) FROM changed",&[Some(&r.tenant),Some(&r.user),Some(&r.key),Some(&r.attempt),Some(&data)])?.ok_or(Error::Conflict)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(plan)
}
pub fn record_activation(config: &Config, r: &Receipt, outcome: &Outcome) -> Result<(), Error> {
    let data = encoded(&outcome.to_value())?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"WITH changed AS (UPDATE spotless_operations SET activation_outcome=$5::jsonb,phase='completed',updated_at=clock_timestamp() WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 AND attempt_id=$4::uuid AND phase='activation_started' RETURNING operation_key) SELECT to_jsonb(changed) FROM changed",&[Some(&r.tenant),Some(&r.user),Some(&r.key),Some(&r.attempt),Some(&data)])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
