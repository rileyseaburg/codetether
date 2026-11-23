//! Claimed, authorized execution of durable billing instance actions.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    loop_http::Services,
};
use crate::{
    http::client::LocalClient,
    instance_scaling::{self, Action, Plan},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Duplicate,
    Superseded,
    Busy,
    Missing,
}
pub(super) fn authorize(services: &Services<'_>, identity: &impl IdentityVerifier) -> Result<(), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(
        &user,
        "admin:access",
        &Object::from([
            ("tenant_id".into(), Value::Null),
            (
                "type".into(),
                Value::String("billing_instance_action".into()),
            ),
        ]),
        services.roles,
    )
    .map_err(|_| Error::Forbidden)?;
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::Forbidden),
        Err(_) => Err(Error::Unavailable),
    }
}
fn begin(services: &Services<'_>) -> Result<Session, Error> {
    let mut conn = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.query("SET LOCAL statement_timeout='15s'", &[])
        .map_err(|_| Error::Unavailable)?;
    Ok(conn)
}
fn same_target(row: &Object) -> bool {
    row.get("namespace") == row.get("current_namespace")
        && row.get("plan") == row.get("current_plan")
}
const CURRENT: &str = "SELECT jsonb_build_object('namespace',a.namespace,'plan',a.plan,'current_namespace',t.k8s_namespace,'current_plan',t.plan,'status',a.status) FROM stripe_instance_actions a JOIN tenants t ON t.id=a.tenant_id WHERE a.event_id=$1";
pub fn run(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    event_id: &str,
    now: &Timestamp,
    client: &LocalClient,
) -> Result<Outcome, Error> {
    run_with(
        services,
        identity,
        event_id,
        now,
        |namespace, action, guard| {
            instance_scaling::apply_checked(client, namespace, action, || {
                guard().map_err(|_| instance_scaling::Error::Unavailable)
            })
            .map_err(|_| Error::OutcomeUnknown)
        },
    )
}
/// Testable executor boundary. Implementations must call guard before each
/// external request. A failed/unknown attempt is never automatically replayed.
pub fn run_with(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    event_id: &str,
    now: &Timestamp,
    execute: impl FnOnce(&str, Action, &mut dyn FnMut() -> Result<(), Error>) -> Result<usize, Error>,
) -> Result<Outcome, Error> {
    authorize(services, identity)?;
    if event_id.is_empty()
        || event_id.len() > 255
        || !event_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(Error::Invalid);
    }
    let mut conn = begin(services)?;
    let Some(owner) = one(
        &mut conn,
        "SELECT jsonb_build_object('tenant_id',tenant_id) FROM stripe_instance_actions WHERE event_id=$1",
        &[Some(event_id)],
    )?
    else {
        return Ok(Outcome::Missing);
    };
    let tenant = text(&owner, "tenant_id")?.ok_or(Error::Invalid)?;
    one(
        &mut conn,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(tenant)],
    )?
    .ok_or(Error::Conflict)?;
    let row=one(&mut conn,"SELECT jsonb_build_object('namespace',a.namespace,'plan',a.plan,'current_namespace',t.k8s_namespace,'current_plan',t.plan,'status',a.status,'action',a.action) FROM stripe_instance_actions a JOIN tenants t ON t.id=a.tenant_id WHERE a.event_id=$1 AND a.tenant_id=$2 FOR UPDATE OF a",&[Some(event_id),Some(tenant)])?.ok_or(Error::Conflict)?;
    match text(&row, "status")? {
        Some("completed") => return Ok(Outcome::Duplicate),
        Some("pending") => (),
        _ => return Ok(Outcome::Busy),
    }
    let pending=one(&mut conn,"SELECT jsonb_build_object('blocked',EXISTS(SELECT 1 FROM stripe_instance_actions other JOIN stripe_instance_actions current ON current.event_id=$1 WHERE other.tenant_id=current.tenant_id AND other.event_id<>current.event_id AND (other.status IN ('running','unknown') OR (other.status='pending' AND (other.created_at,other.event_id)<(current.created_at,current.event_id)))))",&[Some(event_id)])?.ok_or(Error::Unavailable)?;
    if pending.get("blocked") == Some(&Value::Bool(true)) {
        return Ok(Outcome::Busy);
    }
    if !same_target(&row) {
        one(&mut conn,"WITH changed AS (UPDATE stripe_instance_actions SET status='completed',outcome='superseded',completed_at=$2::timestamptz WHERE event_id=$1 RETURNING event_id) SELECT to_jsonb(changed) FROM changed",&[Some(event_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
        command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Outcome::Superseded);
    }
    let namespace = text(&row, "namespace")?.ok_or(Error::Invalid)?.to_owned();
    let action = match text(&row, "action")? {
        Some("suspend") => Action::Suspend,
        Some("scale") => Action::Scale(match text(&row, "plan")? {
            Some("free") => Plan::Free,
            Some("pro") => Plan::Pro,
            Some("enterprise") => Plan::Enterprise,
            _ => return Err(Error::Invalid),
        }),
        _ => return Err(Error::Invalid),
    };
    one(&mut conn,"WITH changed AS (UPDATE stripe_instance_actions SET status='running',attempted_at=$2::timestamptz WHERE event_id=$1 RETURNING event_id) SELECT to_jsonb(changed) FROM changed",&[Some(event_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    drop(conn);
    let mut guard = || {
        authorize(services, identity)?;
        let mut conn = begin(services)?;
        let current = one(&mut conn, CURRENT, &[Some(event_id)])?.ok_or(Error::Conflict)?;
        if !same_target(&current)
            || text(&current, "status")? != Some("running")
            || current.get("namespace") != row.get("namespace")
            || current.get("plan") != row.get("plan")
        {
            return Err(Error::Conflict);
        }
        Ok(())
    };
    let result = guard().and_then(|()| execute(&namespace, action, &mut guard));
    // Receipt recording remains allowed after credential expiry/revocation: no
    // further remote operation occurs here, and unknown work must be visible.
    let mut conn = begin(services).map_err(|_| Error::OutcomeUnknown)?;
    one(
        &mut conn,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(tenant)],
    )
    .map_err(|_| Error::OutcomeUnknown)?
    .ok_or(Error::OutcomeUnknown)?;
    let current = one(&mut conn, CURRENT, &[Some(event_id)])
        .map_err(|_| Error::OutcomeUnknown)?
        .ok_or(Error::OutcomeUnknown)?;
    let success = result.is_ok()
        && same_target(&current)
        && text(&current, "status").ok().flatten() == Some("running");
    let status = if success { "completed" } else { "unknown" };
    let finished = Timestamp::now_naive_utc()
        .map_err(|_| Error::OutcomeUnknown)?
        .isoformat();
    one(&mut conn,"WITH changed AS (UPDATE stripe_instance_actions SET status=$2,outcome=$2,completed_at=CASE WHEN $2='completed' THEN $3::timestamptz ELSE NULL END WHERE event_id=$1 AND status='running' RETURNING event_id) SELECT to_jsonb(changed) FROM changed",&[Some(event_id),Some(status),Some(&finished)]).map_err(|_|Error::OutcomeUnknown)?.ok_or(Error::OutcomeUnknown)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    if success {
        Ok(Outcome::Completed)
    } else {
        Err(Error::OutcomeUnknown)
    }
}
