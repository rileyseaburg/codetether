//! Bounded-memory export from one PostgreSQL snapshot. Output may be partial on
//! error; callers must stage it privately and publish only after success.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
use std::io::Write;
#[derive(Clone, Copy)]
pub enum Format {
    Json,
    Csv,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub messages: u64,
    pub total: u64,
}
fn number(value: Option<&Value>) -> Result<u64, Error> {
    match value {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Unavailable),
        _ => Err(Error::Unavailable),
    }
}
fn output(writer: &mut impl Write, bytes: &[u8]) -> Result<(), Error> {
    writer.write_all(bytes).map_err(|_| Error::Unavailable)
}
fn csv(writer: &mut impl Write, row: &Object) -> Result<(), Error> {
    for (i, key) in [
        "timestamp",
        "type",
        "agent_name",
        "content",
        "response_time",
        "tokens",
        "error",
    ]
    .into_iter()
    .enumerate()
    {
        if i > 0 {
            output(writer, b",")?
        }
        let text = match row.get(key) {
            Some(Value::String(s)) => s.clone(),
            None | Some(Value::Null) => String::new(),
            Some(Value::Number(n)) => n.as_str().into(),
            _ => return Err(Error::Unavailable),
        };
        output(writer, b"\"")?;
        output(writer, text.replace('"', "\"\"").as_bytes())?;
        output(writer, b"\"")?;
    }
    output(writer, b"\r\n")
}
pub fn write(
    config: &Config,
    tenant: &str,
    format: Format,
    limit: Option<u64>,
    writer: &mut impl Write,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Receipt, Error> {
    if tenant.is_empty()
        || tenant.len() > 1024
        || tenant.chars().any(char::is_control)
        || limit == Some(0)
    {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.batch("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL statement_timeout='15s'").map_err(|_|Error::Unavailable)?;
    let owner=one(&mut conn,"SELECT jsonb_build_object('id',id,'tenant_id',id,'type','monitor') FROM tenants WHERE id=$1",&[Some(tenant)])?.ok_or(Error::Forbidden)?;
    authorize(&owner)?;
    let stats = one(
        &mut conn,
        include_str!("../../sql/monitor_stats.sql"),
        &[Some(tenant)],
    )?
    .ok_or(Error::Unavailable)?;
    let total = number(stats.get("total_messages"))?;
    let count = limit.map_or(total, |v| v.min(total));
    let cursor=conn.query("DECLARE monitor_export_cursor NO SCROLL CURSOR FOR SELECT CASE WHEN octet_length((to_jsonb(m)-'tenant_id'-'cursor')::text)>1000000 THEN jsonb_build_object('__oversized',true) ELSE to_jsonb(m)-'tenant_id'-'cursor' END FROM monitor_messages m WHERE tenant_id=$1 ORDER BY timestamp DESC NULLS LAST,cursor DESC",&[Some(tenant)]).map_err(|_|Error::Unavailable)?;
    if cursor.command != "DECLARE CURSOR" || cursor.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    match format {
        Format::Csv => output(
            writer,
            b"Timestamp,Type,Agent,Content,Response Time,Tokens,Error\r\n",
        )?,
        Format::Json => {
            let stamp = Timestamp::now_naive_utc()
                .map_err(|_| Error::Unavailable)?
                .isoformat();
            let prefix = format!(
                "{{\"export_date\":{},\"message_count\":{count},\"total_in_database\":{total},\"stats\":{},\"messages\":[",
                json::encode(&Value::String(stamp)),
                json::encode(&Value::Object(stats))
            );
            output(writer, prefix.as_bytes())?;
        }
    }
    let mut written = 0;
    while written < count {
        authorize(&owner)?;
        let batch = conn
            .query("FETCH FORWARD 16 FROM monitor_export_cursor", &[])
            .map_err(|_| Error::Unavailable)?;
        if batch.transaction != Transaction::InTransaction
            || !batch.command.starts_with("FETCH ")
            || batch.columns.len() != 1
            || batch.rows.is_empty()
            || batch.rows.len() > 16
        {
            return Err(Error::Unavailable);
        }
        for cells in batch
            .rows
            .into_iter()
            .take((count - written).min(16) as usize)
        {
            let [Some(raw)] = cells.as_slice() else {
                return Err(Error::Unavailable);
            };
            let Value::Object(row) = json::parse(raw).map_err(|_| Error::Unavailable)? else {
                return Err(Error::Unavailable);
            };
            if row.get("__oversized") == Some(&Value::Bool(true)) {
                return Err(Error::Unavailable);
            }
            authorize(&owner)?;
            match format {
                Format::Json => {
                    if written > 0 {
                        output(writer, b",")?
                    }
                    output(writer, json::encode(&Value::Object(row)).as_bytes())?;
                }
                Format::Csv => csv(writer, &row)?,
            }
            written += 1;
        }
    }
    authorize(&owner)?;
    if matches!(format, Format::Json) {
        output(writer, b"]}")?
    }
    writer.flush().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "ROLLBACK", Transaction::Idle)?;
    Ok(Receipt {
        messages: written,
        total,
    })
}
