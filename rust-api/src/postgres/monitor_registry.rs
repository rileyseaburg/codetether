//! Durable equivalent of monitor register_agent/update_agent_status.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{json::Object, timestamp::Timestamp};
fn valid(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
pub fn register(
    config: &Config,
    tenant: &str,
    id: &str,
    name: &str,
    now: &Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    if !valid(name, 255) {
        return Err(Error::Invalid);
    }
    change(config, tenant, id, Some(name), "active", now, authorize)
}
pub fn set_status(
    config: &Config,
    tenant: &str,
    id: &str,
    status: &str,
    now: &Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    change(config, tenant, id, None, status, now, authorize)
}
fn change(
    config: &Config,
    tenant: &str,
    id: &str,
    name: Option<&str>,
    status: &str,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    if !valid(tenant, 1024) || !valid(id, 512) || !valid(status, 64) {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let Some(owner) = one(
        &mut conn,
        "SELECT jsonb_build_object('id',id,'tenant_id',id,'type','monitor') FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(tenant)],
    )?
    else {
        return Ok(false);
    };
    authorize(&owner)?;
    let stamp = now.isoformat();
    let result = if let Some(name) = name {
        one(
            &mut conn,
            "WITH updated AS (INSERT INTO monitor_agents(tenant_id,id,name,status,messages_count,last_seen) VALUES($1,$2,$3,'active',0,$4::timestamptz) ON CONFLICT(tenant_id,id) DO UPDATE SET name=EXCLUDED.name,status='active',messages_count=0,last_seen=EXCLUDED.last_seen RETURNING id) SELECT jsonb_build_object('id',id) FROM updated",
            &[Some(tenant), Some(id), Some(name), Some(&stamp)],
        )?
    } else {
        one(
            &mut conn,
            "WITH updated AS (UPDATE monitor_agents SET status=$3,last_seen=$4::timestamptz WHERE tenant_id=$1 AND id=$2 RETURNING id) SELECT jsonb_build_object('id',id) FROM updated",
            &[Some(tenant), Some(id), Some(status), Some(&stamp)],
        )?
    };
    authorize(&owner)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result.is_some())
}
