//! Durable tenant-local replacement for the process-global memory-agent dictionary.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows},
    usage::Config,
};
use crate::{
    agent_memory::Command,
    json::{Object, Value},
};
pub fn run(
    config: &Config,
    tenant: &str,
    operation: &Command,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<String>, Error> {
    if tenant.is_empty() || tenant.len() > 1024 || tenant.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    match operation {
        Command::Store { key, value }
            if key.is_empty()
                || key.len() > 256
                || value.is_empty()
                || value.len() > 8192
                || key.chars().any(char::is_control)
                || value.contains('\0') =>
        {
            return Err(Error::Invalid);
        }
        Command::Get(key) | Command::Delete(key)
            if key.is_empty() || key.len() > 256 || key.chars().any(char::is_control) =>
        {
            return Err(Error::Invalid);
        }
        _ => (),
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.batch("SET LOCAL statement_timeout='10s'")
        .map_err(|_| Error::Unavailable)?;
    // The tenant row serializes the quota check and mutations, including absent keys.
    let Some(owner) = one(
        &mut conn,
        "SELECT jsonb_build_object('tenant_id',id,'type','agent') FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    authorize(&owner)?;
    let text = match operation {
        Command::Store { key, value } => {
            let count=one(&mut conn,"SELECT jsonb_build_object('count',count(*),'existing',COALESCE(bool_or(key=$2),false)) FROM agent_memory_entries WHERE tenant_id=$1",&[Some(tenant),Some(key)])?.ok_or(Error::Unavailable)?;
            let Some(Value::Number(number)) = count.get("count") else {
                return Err(Error::Unavailable);
            };
            if number
                .as_str()
                .parse::<u64>()
                .map_err(|_| Error::Unavailable)?
                >= 1000
                && count.get("existing") != Some(&Value::Bool(true))
            {
                return Err(Error::Conflict);
            }
            one(&mut conn,"WITH saved AS (INSERT INTO agent_memory_entries(tenant_id,key,value) VALUES ($1,$2,$3) ON CONFLICT(tenant_id,key) DO UPDATE SET value=EXCLUDED.value,updated_at=clock_timestamp() RETURNING key) SELECT to_jsonb(saved) FROM saved",&[Some(tenant),Some(key),Some(value)])?.ok_or(Error::Unavailable)?;
            format!("Stored '{value}' with key '{key}'")
        }
        Command::Get(key) => {
            let row = one(
                &mut conn,
                "SELECT jsonb_build_object('value',value) FROM agent_memory_entries WHERE tenant_id=$1 AND key=$2",
                &[Some(tenant), Some(key)],
            )?;
            match row {
                Some(row) => {
                    let Some(Value::String(value)) = row.get("value") else {
                        return Err(Error::Unavailable);
                    };
                    format!("Retrieved '{key}': {value}")
                }
                None => format!("No data found for key '{key}'"),
            }
        }
        Command::Delete(key) => {
            let deleted=one(&mut conn,"WITH deleted AS (DELETE FROM agent_memory_entries WHERE tenant_id=$1 AND key=$2 RETURNING key) SELECT to_jsonb(deleted) FROM deleted",&[Some(tenant),Some(key)])?.is_some();
            if deleted {
                format!("Deleted key '{key}'")
            } else {
                format!("Key '{key}' not found")
            }
        }
        Command::List => {
            let entries = rows(
                &mut conn,
                "SELECT jsonb_build_object('key',key) FROM agent_memory_entries WHERE tenant_id=$1 ORDER BY position LIMIT 1001",
                &[Some(tenant)],
            )?;
            if entries.len() > 1000 {
                return Err(Error::Unavailable);
            }
            let keys = entries
                .iter()
                .map(|row| match row.get("key") {
                    Some(Value::String(key)) if key.len() <= 256 => Ok(key.as_str()),
                    _ => Err(Error::Unavailable),
                })
                .collect::<Result<Vec<_>, _>>()?;
            if keys.is_empty() {
                "No data stored in memory".into()
            } else {
                format!("Stored keys ({}): {}", keys.len(), keys.join(", "))
            }
        }
        Command::Reply(reply) => (*reply).into(),
    };
    authorize(&owner)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(text))
}
