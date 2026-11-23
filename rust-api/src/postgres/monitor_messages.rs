//! Tenant-owned monitoring log. All native producers serialize on the tenant
//! row before allocating cursors, so polling cannot skip late commits.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows},
    usage::Config,
};
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};

pub struct Message<'a> {
    pub id: &'a str,
    pub timestamp: &'a Timestamp,
    pub kind: &'a str,
    pub agent_name: &'a str,
    pub content: &'a str,
    pub metadata: &'a Object,
    pub response_time: Option<f32>,
    pub tokens: Option<i32>,
    pub error: Option<&'a str>,
}

fn identifier(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

/// The tenant must come from verified identity, never message metadata.
/// Duplicate IDs fail without changing the previous message.
pub fn append(
    config: &Config,
    tenant: &str,
    message: &Message<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Object>, Error> {
    let metadata = json::encode(&Value::Object(message.metadata.clone()));
    if !identifier(tenant, 1024)
        || !identifier(message.id, 512)
        || !identifier(message.kind, 64)
        || !identifier(message.agent_name, 255)
        || message.content.len() > 65536
        || metadata.len() > 65536
        || message.error.is_some_and(|v| v.len() > 65536)
        || message.content.len() + metadata.len() + message.error.map_or(0, str::len) > 131072
        || message
            .response_time
            .is_some_and(|v| !v.is_finite() || v < 0.0)
        || message.tokens.is_some_and(|v| v < 0)
        || message.content.contains('\0')
        || message.error.is_some_and(|v| v.contains('\0'))
    {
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
        return Ok(None);
    };
    authorize(&owner)?;
    let timestamp = message.timestamp.isoformat();
    let response = message.response_time.map(|v| v.to_string());
    let tokens = message.tokens.map(|v| v.to_string());
    let inserted = one(&mut conn,
        "WITH inserted AS (INSERT INTO monitor_messages(id,tenant_id,timestamp,type,agent_name,content,metadata,response_time,tokens,error) VALUES ($1,$2,$3::timestamptz,$4,$5,$6,$7::jsonb,$8::real,$9::integer,$10) ON CONFLICT(id) DO NOTHING RETURNING *) SELECT to_jsonb(inserted) FROM inserted",
        &[Some(message.id),Some(tenant),Some(&timestamp),Some(message.kind),Some(message.agent_name),Some(message.content),Some(&metadata),response.as_deref(),tokens.as_deref(),message.error])?.ok_or(Error::Conflict)?;
    authorize(&owner)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(inserted))
}

/// Ascending durable cursor page. Unowned legacy records are never returned.
/// Pages are limited to 100 records and 2 MiB; oversized historic data fails
/// explicitly instead of advancing past unseen messages.
pub fn page(
    config: &Config,
    tenant: &str,
    after: i64,
    limit: usize,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Vec<Object>>, Error> {
    if !identifier(tenant, 1024) || after < 0 || !(1..=100).contains(&limit) {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let Some(owner) = one(
        &mut conn,
        "SELECT jsonb_build_object('id',id,'tenant_id',id,'type','monitor') FROM tenants WHERE id=$1 FOR SHARE",
        &[Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    authorize(&owner)?;
    let entries = rows(
        &mut conn,
        "SELECT CASE WHEN octet_length(to_jsonb(m)::text)>2097152 THEN jsonb_build_object('__oversized',true) ELSE to_jsonb(m) END FROM monitor_messages m WHERE tenant_id=$1 AND cursor>$2::bigint ORDER BY cursor LIMIT $3::integer",
        &[
            Some(tenant),
            Some(&after.to_string()),
            Some(&limit.to_string()),
        ],
    )?;
    let mut bytes = 0;
    for entry in &entries {
        bytes += json::encode(&Value::Object(entry.clone())).len();
        if entry.get("__oversized") == Some(&Value::Bool(true)) || bytes > 2097152 {
            return Err(Error::Unavailable);
        }
    }
    authorize(&owner)?;
    command(&mut conn, "ROLLBACK", Transaction::Idle)?;
    Ok(Some(entries))
}
