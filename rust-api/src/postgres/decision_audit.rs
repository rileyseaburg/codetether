//! Audit insertion composed into its caller's state-changing transaction.
use super::{
    Session,
    execution_claim::{Error, one},
};
use crate::{
    ids::Uuid,
    json::{self, Value},
    timestamp::Timestamp,
};

pub(super) struct Decision<'a> {
    pub kind: &'a str,
    pub description: &'a str,
    pub trigger: Value,
    pub decision: Value,
    pub task: Option<&'a str>,
    pub outcome: &'a str,
}

/// The caller supplies tenant/user from its locked loop, never task metadata.
/// Failure aborts the surrounding operation: no unaudited state transition.
pub(super) fn record_loop(
    connection: &mut Session,
    tenant: &str,
    user: Option<&str>,
    now: &Timestamp,
    event: Decision<'_>,
) -> Result<(), Error> {
    record(connection, tenant, user, now, event, "perpetual_loop")
}
pub(super) fn record_rule(
    connection: &mut Session,
    tenant: &str,
    user: Option<&str>,
    now: &Timestamp,
    event: Decision<'_>,
) -> Result<(), Error> {
    record(connection, tenant, user, now, event, "rule_engine")
}
fn record(
    connection: &mut Session,
    tenant: &str,
    user: Option<&str>,
    now: &Timestamp,
    event: Decision<'_>,
    source: &str,
) -> Result<(), Error> {
    let id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    one(connection,
        "WITH inserted AS (INSERT INTO autonomous_decisions(id,tenant_id,user_id,source,decision_type,description,trigger_data,decision_data,task_id,outcome,cost_cents,created_at) VALUES ($1,$2,$3,$11,$4,$5,$6::jsonb,$7::jsonb,$8,$9,0,$10::timestamptz) RETURNING id) SELECT to_jsonb(inserted) FROM inserted",
        &[Some(&id),Some(tenant),user,Some(event.kind),Some(event.description),
          Some(&json::encode(&event.trigger)),Some(&json::encode(&event.decision)),
          event.task,Some(event.outcome),Some(&now.isoformat()),Some(source)])?
        .ok_or(Error::Unavailable)?;
    Ok(())
}

/// Settle pending audit outcomes from the authoritative terminal task row.
/// A requeued task stays pending; costs and prior terminal decisions are kept.
pub(super) fn settle_task(connection: &mut Session, tenant: &str, task: &str) -> Result<(), Error> {
    one(connection,
        "WITH changed AS (UPDATE autonomous_decisions a SET outcome=CASE t.status WHEN 'completed' THEN 'success' WHEN 'cancelled' THEN 'skipped' ELSE 'failed' END FROM tasks t WHERE t.id=$2 AND t.tenant_id=$1 AND a.task_id=t.id AND a.tenant_id=t.tenant_id AND a.outcome='pending' AND t.status IN ('completed','failed','cancelled') RETURNING a.id) SELECT jsonb_build_object('updated',count(*)) FROM changed",
        &[Some(tenant),Some(task)])?.ok_or(Error::Unavailable)?;
    Ok(())
}
