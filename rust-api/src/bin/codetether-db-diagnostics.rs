//! Aggregate-only database diagnostics; never prints connection strings or rows.
use codetether_api::{
    json,
    postgres::{Session, Transaction, usage::Config},
};
use std::{process::ExitCode, time::Duration};

fn run() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"]
        || args == ["-h"]
        || args == ["--worker-registry-size", "--help"]
        || args == ["--worker-registry-size", "-h"]
    {
        println!(
            "Usage: codetether-db-diagnostics --worker-registry-size\n       codetether-db-diagnostics --worker-query-check TENANT\n\nReads DATABASE_URL (or A2A_DATABASE_URL). Prints worker counts and model-catalog byte sizes grouped by activity in the last 24 hours, then workspace counts and configuration byte sizes. Runs a read-only snapshot with a 15-second statement timeout. Uses the native PostgreSQL transport: Unix sockets or loopback TCP, no remote TLS. Does not apply migrations or print payloads or credentials. Worker-query check uses the API SQL with its default 24-hour filter, no live connection overrides, and a 5 MB response budget."
        );
        return Ok(());
    }
    let tenant = match args.as_slice() {
        [mode] if mode == "--worker-registry-size" => None,
        [mode, tenant]
            if mode == "--worker-query-check"
                && !tenant.is_empty()
                && tenant.len() <= 1024
                && !tenant.contains('\0') =>
        {
            Some(tenant.as_str())
        }
        _ => return Err("invalid diagnostic arguments; use --help"),
    };
    let url = match std::env::var("DATABASE_URL") {
        Ok(url) if !url.is_empty() => url,
        Ok(_) | Err(std::env::VarError::NotPresent) => std::env::var("A2A_DATABASE_URL")
            .map_err(|_| "DATABASE_URL or A2A_DATABASE_URL is required")?,
        Err(_) => return Err("invalid DATABASE_URL"),
    };
    let config = Config::from_url(&url, Duration::from_secs(15))
        .map_err(|_| "invalid or unsupported database URL")?;
    let mut connection = config.connect().map_err(|_| "database connection failed")?;
    for (sql, command) in [
        ("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY", "BEGIN"),
        ("SET LOCAL statement_timeout = '15s'", "SET"),
    ] {
        let result = connection
            .query(sql, &[])
            .map_err(|_| "cannot start read-only diagnostic")?;
        if result.command != command || result.transaction != Transaction::InTransaction {
            return Err("invalid diagnostic transaction state");
        }
    }
    let output = if let Some(tenant) = tenant {
        vec![worker_query(&mut connection, tenant)?]
    } else {
        registry_size(&mut connection)?
    };
    let committed = connection
        .query("COMMIT", &[])
        .map_err(|_| "cannot finish diagnostic snapshot")?;
    if committed.command != "COMMIT" || committed.transaction != Transaction::Idle {
        return Err("invalid diagnostic completion");
    }
    for value in output {
        println!("{}", json::encode(&value));
    }
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("codetether-db-diagnostics: {error}");
            ExitCode::FAILURE
        }
    }
}

fn registry_size(connection: &mut Session) -> Result<Vec<json::Value>, &'static str> {
    let result = connection
        .query(
            r#"
        SELECT
          (SELECT COALESCE(jsonb_agg(summary ORDER BY recent NULLS LAST), '[]'::jsonb)
           FROM (SELECT (last_seen >= NOW() - INTERVAL '24 hours') AS recent,
                        count(*) AS workers,
                        coalesce(sum(octet_length(models::text)),0) AS model_json_bytes,
                        coalesce(max(octet_length(models::text)),0) AS largest_catalog_bytes
                 FROM workers GROUP BY recent) summary)::text,
          (SELECT jsonb_build_object('workspaces',count(*),
                        'config_bytes',coalesce(sum(octet_length(agent_config::text)),0))
           FROM workspaces)::text
    "#,
            &[],
        )
        .map_err(|_| "worker registry diagnostic query failed")?;
    if result.transaction != Transaction::InTransaction
        || result.rows.len() != 1
        || result.rows[0].len() != 2
    {
        return Err("invalid diagnostic result");
    }
    let mut output = Vec::new();
    for value in &result.rows[0] {
        let value = value.as_ref().ok_or("missing diagnostic result")?;
        output.push(json::parse(value).map_err(|_| "invalid diagnostic JSON")?);
    }
    Ok(output)
}

fn worker_query(connection: &mut Session, tenant: &str) -> Result<json::Value, &'static str> {
    use json::{Object, Value};
    let snapshot=connection.query("SELECT NOW()::text, count(*)::text, COALESCE(sum(octet_length(models::text)),0)::text FROM workers WHERE tenant_id=$1", &[Some(tenant)]).map_err(|_| "cannot read worker-query snapshot")?;
    if snapshot.transaction != Transaction::InTransaction {
        return Err("invalid diagnostic snapshot state");
    }
    let [row] = snapshot.rows.as_slice() else {
        return Err("invalid worker-query snapshot");
    };
    let [Some(now), Some(count), Some(bytes)] = row.as_slice() else {
        return Err("invalid worker-query snapshot");
    };
    let stored_workers = count.parse::<u64>().map_err(|_| "invalid worker count")?;
    let stored_bytes = bytes
        .parse::<u64>()
        .map_err(|_| "invalid worker storage size")?;
    let visible = connection
        .query(
            include_str!("../../sql/list_visible_workers.sql"),
            &[
                Some(tenant),
                None,
                Some(now),
                Some("[]"),
                Some("false"),
                Some("24"),
            ],
        )
        .map_err(|_| "native worker query failed")?;
    if visible.transaction != Transaction::InTransaction || visible.rows.len() > 4096 {
        return Err("native worker query exceeds row limit");
    }
    let mut models_bytes = 0_u64;
    let mut response_bytes = 0_u64;
    for row in &visible.rows {
        let [Some(raw)] = row.as_slice() else {
            return Err("invalid native worker row");
        };
        response_bytes += raw.len() as u64;
        if response_bytes >= 5_000_000 {
            return Err("native worker query exceeds response budget");
        }
        let Value::Object(row) = json::parse(raw).map_err(|_| "invalid native worker JSON")? else {
            return Err("invalid native worker JSON");
        };
        let Some(models @ Value::Array(_)) = row.get("models") else {
            return Err("invalid worker model catalog");
        };
        models_bytes += json::encode(models).len() as u64;
    }
    Ok(Value::Object(Object::from([
        (
            "visible_workers".into(),
            Value::from(visible.rows.len() as u64),
        ),
        ("stored_workers".into(), Value::from(stored_workers)),
        ("stored_model_bytes".into(), Value::from(stored_bytes)),
        ("bulk_model_bytes".into(), Value::from(models_bytes)),
        ("response_bytes".into(), Value::from(response_bytes)),
        ("bounded".into(), Value::Bool(true)),
    ])))
}
