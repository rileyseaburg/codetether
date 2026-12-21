//! Durable tenant session control. Admission holds a shared lock until commit.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::json::Object;

pub(super) fn admit(c: &mut Session, tenant: &str) -> Result<(), Error> {
    one(c, "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 AND NOT sessions_stopped FOR SHARE", &[Some(tenant)])?
        .ok_or(Error::Conflict)?;
    Ok(())
}

pub(super) fn control(
    config: &Config,
    tenant: &str,
    actor: &str,
    enabled: Option<bool>,
    still_authorized: impl FnOnce() -> bool,
) -> Result<Object, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut changes = Object::new();
    if let Some(stop) = enabled {
        one(
            &mut c,
            "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR NO KEY UPDATE",
            &[Some(tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        c.query(
            "WITH changed AS (
            UPDATE tenants SET sessions_stopped=$2::boolean, updated_at=NOW()
            WHERE id=$1 AND sessions_stopped<>$2::boolean RETURNING id
        ) INSERT INTO tenant_session_stop_events(tenant_id,actor_id,enabled)
          SELECT id,$3,$2::boolean FROM changed",
            &[
                Some(tenant),
                Some(if stop { "true" } else { "false" }),
                Some(actor),
            ],
        )
        .map_err(|_| Error::Unavailable)?;
        if stop {
            changes = one(
                &mut c,
                include_str!("../../sql/stop_tenant_sessions.sql"),
                &[Some(tenant)],
            )?
            .ok_or(Error::Unavailable)?;
        }
    }
    let mut state = one(
        &mut c,
        "SELECT jsonb_build_object(
        'tenant_id',id, 'enabled',sessions_stopped,
        'active_sessions',(SELECT count(*) FROM sessions s
            WHERE s.worker_status IN ('running','active')
              AND (s.tenant_id=$1 OR s.tenant_id IS NULL)
              AND ((s.workspace_id IS NULL AND s.tenant_id=$1) OR EXISTS (
                  SELECT 1 FROM workspaces w WHERE w.id=s.workspace_id AND w.tenant_id=$1))),
        'pending_cancellations',(SELECT count(*) FROM execution_cancellation_requests
            WHERE tenant_id=$1 AND acknowledged_at IS NULL))
        FROM tenants WHERE id=$1",
        &[Some(tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    for (key, value) in changes.iter() {
        state.insert(key.clone(), value.clone());
    }
    if enabled.is_some() && !still_authorized() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(state)
}
