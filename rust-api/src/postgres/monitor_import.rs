//! Explicit operator assignment of legacy monitoring exports to a tenant.
//! Imports are atomic, repeatable and never overwrite conflicting message IDs.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
use std::collections::BTreeSet;
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub inserted: usize,
    pub existing: usize,
    pub applied: bool,
}
fn string<'a>(row: &'a Object, key: &str, max: usize, empty: bool) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(v))
            if v.len() <= max && (empty || !v.is_empty()) && !v.contains('\0') =>
        {
            Ok(v)
        }
        _ => Err(Error::Invalid),
    }
}
fn prepare(source: &str, tenant: &str) -> Result<Vec<String>, Error> {
    if tenant.is_empty()
        || tenant.len() > 1024
        || tenant.chars().any(char::is_control)
        || source.len() > 1048576
    {
        return Err(Error::Invalid);
    }
    let value = json::parse(source).map_err(|_| Error::Invalid)?;
    let values = match &value {
        Value::Array(rows) => rows,
        Value::Object(export) => match export.get("messages") {
            Some(Value::Array(rows)) => rows,
            _ => return Err(Error::Invalid),
        },
        _ => return Err(Error::Invalid),
    };
    if values.is_empty() || values.len() > 1000 {
        return Err(Error::Invalid);
    }
    let mut ids = BTreeSet::new();
    let mut result = Vec::new();
    for value in values {
        let Value::Object(row) = value else {
            return Err(Error::Invalid);
        };
        if row.keys().any(|k| {
            !matches!(
                k.as_str(),
                "id" | "timestamp"
                    | "type"
                    | "agent_name"
                    | "content"
                    | "metadata"
                    | "response_time"
                    | "tokens"
                    | "error"
            )
        }) {
            return Err(Error::Invalid);
        }
        let id = string(row, "id", 512, false)?;
        if !ids.insert(id.to_owned()) || id.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        for (key, max) in [("type", 64), ("agent_name", 255)] {
            if string(row, key, max, false)?.chars().any(char::is_control) {
                return Err(Error::Invalid);
            }
        }
        let content = string(row, "content", 65536, true)?;
        let timestamp = Timestamp::from_value(row.get("timestamp").ok_or(Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
            .isoformat();
        let metadata = match row.get("metadata") {
            Some(Value::Object(v)) => v.clone(),
            None | Some(Value::Null) => Object::new(),
            _ => return Err(Error::Invalid),
        };
        let metadata_len = json::encode(&Value::Object(metadata.clone())).len();
        if metadata_len > 65536 {
            return Err(Error::Invalid);
        }
        let error = match row.get("error") {
            None | Some(Value::Null) => Value::Null,
            Some(Value::String(v)) if v.len() <= 65536 && !v.contains('\0') => {
                Value::String(v.clone())
            }
            _ => return Err(Error::Invalid),
        };
        let error_len = match &error {
            Value::String(s) => s.len(),
            _ => 0,
        };
        if content.len() + metadata_len + error_len > 131072 {
            return Err(Error::Invalid);
        }
        let tokens = match row.get("tokens") {
            None | Some(Value::Null) => Value::Null,
            Some(Value::Number(n)) => {
                let n = n.as_str().parse::<i32>().map_err(|_| Error::Invalid)?;
                if n < 0 {
                    return Err(Error::Invalid);
                }
                Value::from(i64::from(n))
            }
            _ => return Err(Error::Invalid),
        };
        let response = match row.get("response_time") {
            None | Some(Value::Null) => Value::Null,
            Some(Value::Number(n)) => {
                let v = n.as_str().parse::<f32>().map_err(|_| Error::Invalid)?;
                if !v.is_finite() || v < 0.0 {
                    return Err(Error::Invalid);
                }
                Value::Number(n.clone())
            }
            _ => return Err(Error::Invalid),
        };
        let mut normalized = row.clone();
        for (k, v) in [
            ("tenant_id", Value::String(tenant.into())),
            ("timestamp", Value::String(timestamp)),
            ("metadata", Value::Object(metadata)),
            ("tokens", tokens),
            ("response_time", response),
            ("error", error),
        ] {
            normalized.insert(k.into(), v);
        }
        result.push(json::encode(&Value::Object(normalized)));
    }
    Ok(result)
}
/// The caller authorizes the explicit operator tenant assignment. Preview takes
/// the same locks and checks conflicts, but performs no inserts or sequence use.
pub fn run(
    config: &Config,
    tenant: &str,
    source: &str,
    apply: bool,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Receipt>, Error> {
    let entries = prepare(source, tenant)?;
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
        .map_err(|_| Error::Unavailable)?;
    let Some(owner) = one(
        &mut conn,
        "SELECT jsonb_build_object('id',id,'tenant_id',id,'type','monitor') FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    authorize(&owner)?;
    let mut receipt = Receipt {
        inserted: 0,
        existing: 0,
        applied: apply,
    };
    for entry in entries {
        let existing = one(
            &mut conn,
            "WITH incoming AS (SELECT * FROM jsonb_populate_record(NULL::monitor_messages,$1::jsonb)) SELECT jsonb_build_object('matches',(to_jsonb(m)-'cursor')=(to_jsonb(i)-'cursor')) FROM monitor_messages m CROSS JOIN incoming i WHERE m.id=i.id FOR UPDATE OF m",
            &[Some(&entry)],
        )?;
        if let Some(existing) = existing {
            if existing.get("matches") != Some(&Value::Bool(true)) {
                return Err(Error::Conflict);
            }
            receipt.existing += 1;
        } else {
            if apply {
                let inserted = one(
                    &mut conn,
                    "WITH incoming AS (SELECT * FROM jsonb_populate_record(NULL::monitor_messages,$1::jsonb)), inserted AS (INSERT INTO monitor_messages(id,tenant_id,timestamp,type,agent_name,content,metadata,response_time,tokens,error) SELECT id,tenant_id,timestamp,type,agent_name,content,metadata,response_time,tokens,error FROM incoming ON CONFLICT(id) DO NOTHING RETURNING id) SELECT jsonb_build_object('id',id) FROM inserted",
                    &[Some(&entry)],
                )?;
                if inserted.is_none() {
                    return Err(Error::Conflict);
                }
            }
            receipt.inserted += 1;
        }
        authorize(&owner)?;
    }
    authorize(&owner)?;
    if apply {
        command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?
    } else {
        command(&mut conn, "ROLLBACK", Transaction::Idle)?
    }
    Ok(Some(receipt))
}
