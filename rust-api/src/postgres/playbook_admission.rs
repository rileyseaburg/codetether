//! Global marketing playbook admission: identity, daily quota, run and audit are
//! established before any external action. Interrupted runs consume their quota.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    loop_http::Services,
};
use crate::{
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Admitted,
    DailyCapReached,
}
pub struct Request<'a> {
    pub id: &'a str,
    pub playbook: &'a str,
    pub trigger: &'a Object,
    pub now: &'a Timestamp,
}
/// The caller retains `id` and must inspect it after an uncertain COMMIT rather
/// than create a fresh id and execute the same request again.
pub fn admit(
    services: Services<'_>,
    identity: &impl IdentityVerifier,
    request: Request<'_>,
) -> Result<Admission, Error> {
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
    let tenant = text(&user, "tenant_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let actor = text(&user, "user_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    if request.id.is_empty()
        || request.id.len() > 128
        || request.id.chars().any(char::is_control)
        || crate::marketing::steps(request.playbook).is_none()
    {
        return Err(Error::Invalid);
    }
    let trigger = json::encode(&Value::Object(request.trigger.clone()));
    if trigger.len() > 65536 {
        return Err(Error::Invalid);
    }
    let now = request.now.isoformat();
    let mut conn = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    if conn
        .batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?
        != Transaction::InTransaction
    {
        return Err(Error::Unavailable);
    }
    // Unique run reservation detects repeat IDs even after quota exhaustion.
    let inserted = one(
        &mut conn,
        "WITH added AS (INSERT INTO marketing_playbook_runs(id,playbook,actor_tenant_id,actor_user_id,trigger_data,started_at) VALUES ($1,$2,$3,$4,$5::jsonb,$6::timestamptz) ON CONFLICT DO NOTHING RETURNING id) SELECT to_jsonb(added) FROM added",
        &[
            Some(request.id),
            Some(request.playbook),
            Some(tenant),
            Some(actor),
            Some(&trigger),
            Some(&now),
        ],
    )?;
    if inserted.is_none() {
        return Err(Error::Conflict);
    }
    let quota = one(
        &mut conn,
        "WITH reserved AS (INSERT INTO marketing_playbook_daily_runs(playbook,run_day,executions) VALUES ($1,($2::timestamptz AT TIME ZONE 'UTC')::date,1) ON CONFLICT (playbook,run_day) DO UPDATE SET executions=marketing_playbook_daily_runs.executions+1 WHERE marketing_playbook_daily_runs.executions<3 RETURNING executions) SELECT to_jsonb(reserved) FROM reserved",
        &[Some(request.playbook), Some(&now)],
    )?;
    if quota.is_none() {
        command(&mut conn, "ROLLBACK", Transaction::Idle)?;
        return Ok(Admission::DailyCapReached);
    }
    let audit_id = format!("playbook-start:{}", request.id);
    one(&mut conn,"WITH added AS (INSERT INTO autonomous_decisions(id,tenant_id,user_id,source,decision_type,description,trigger_data,decision_data,outcome,created_at) VALUES ($1,$2,$3,'marketing_orchestrator','playbook_started','Marketing playbook admitted',$4::jsonb,jsonb_build_object('playbook',$5::text,'run_id',$6::text),'pending',$7::timestamptz) RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(&audit_id),Some(tenant),Some(actor),Some(&trigger),Some(request.playbook),Some(request.id),Some(&now)])?.ok_or(Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Admission::Admitted)
}
