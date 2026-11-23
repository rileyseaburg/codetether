//! Durable monitor event cursor reads. A missing cursor captures the current
//! head without replaying history, matching the legacy live subscription.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::json::{Object, Value};
pub struct Page {
    pub head: i64,
    pub event: Option<Object>,
}
pub fn read(
    config: &Config,
    tenant: &str,
    after: Option<i64>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Page>, Error> {
    if tenant.is_empty()
        || tenant.len() > 1024
        || tenant.chars().any(char::is_control)
        || after.is_some_and(|v| v < 0)
    {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?;
    let Some(owner) = one(
        &mut conn,
        "SELECT jsonb_build_object('id',id,'tenant_id',id,'type','monitor') FROM tenants WHERE id=$1 FOR SHARE",
        &[Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    authorize(&owner)?;
    let head=one(&mut conn,"SELECT jsonb_build_object('head',COALESCE(max(cursor),0)) FROM monitor_events WHERE tenant_id=$1",&[Some(tenant)])?.ok_or(Error::Unavailable)?;
    let Some(Value::Number(n)) = head.get("head") else {
        return Err(Error::Unavailable);
    };
    let head = n.as_str().parse::<i64>().map_err(|_| Error::Unavailable)?;
    if after.is_some_and(|n| n > head) {
        return Err(Error::Invalid);
    }
    let event = if let Some(after) = after {
        one(
            &mut conn,
            "SELECT CASE WHEN octet_length(payload::text)>2097152 THEN jsonb_build_object('__oversized',true) ELSE jsonb_build_object('cursor',cursor,'event_name',event_name,'payload',payload) END FROM monitor_events WHERE tenant_id=$1 AND cursor>$2::bigint ORDER BY cursor LIMIT 1",
            &[Some(tenant), Some(&after.to_string())],
        )?
    } else {
        None
    };
    if event
        .as_ref()
        .is_some_and(|e| e.get("__oversized") == Some(&Value::Bool(true)))
    {
        return Err(Error::Unavailable);
    }
    authorize(&owner)?;
    command(&mut conn, "ROLLBACK", Transaction::Idle)?;
    Ok(Some(Page { head, event }))
}
