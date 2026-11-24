//! Explicit legacy RLS enablement, separate from automatic schema migrations.
use super::{Transaction, usage::Config};

/// Apply the retained administrator SQL under the schema lock in one transaction.
/// A commit error has an unknown outcome and must not be retried automatically.
pub fn enable(config: &Config) -> Result<(), &'static str> {
    let mut connection = config
        .connect()
        .map_err(|_| "RLS database connection failed")?;
    connection.batch("BEGIN; SET LOCAL statement_timeout='60s'; SET LOCAL lock_timeout='5s'; SELECT pg_advisory_xact_lock(1129268293,1);")
        .map_err(|_| "cannot acquire RLS schema lock")?;
    let sql = include_str!("../../migrations/enable_rls.sql")
        .lines()
        .filter(|line| !matches!(line.trim(), "BEGIN;" | "COMMIT;"))
        .collect::<Vec<_>>()
        .join("\n");
    if connection
        .batch(&sql)
        .map_err(|_| "RLS enablement failed and was rolled back")?
        != Transaction::InTransaction
    {
        return Err("invalid RLS transaction state");
    }
    let committed = connection
        .query("COMMIT", &[])
        .map_err(|_| "RLS commit outcome unknown")?;
    if committed.transaction != Transaction::Idle || committed.command != "COMMIT" {
        return Err("RLS commit outcome unknown");
    }
    Ok(())
}
