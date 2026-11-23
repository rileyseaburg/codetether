//! Aggregate-only database diagnostics; never prints connection strings or rows.
use codetether_api::{
    json,
    postgres::{Transaction, usage::Config},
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
            "Usage: codetether-db-diagnostics --worker-registry-size\n\nReads DATABASE_URL (or A2A_DATABASE_URL). Prints worker counts and model-catalog byte sizes grouped by activity in the last 24 hours, then workspace counts and configuration byte sizes. Runs a read-only snapshot with a 15-second statement timeout. Uses the native PostgreSQL transport: Unix sockets or loopback TCP, no remote TLS. Does not apply migrations or print payloads or credentials."
        );
        return Ok(());
    }
    if args != ["--worker-registry-size"] {
        return Err("expected --worker-registry-size; use --help");
    }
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
