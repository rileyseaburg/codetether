//! Bounded daily maintenance for tenant-owned perpetual loops.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, rows},
    usage::Config,
};
use crate::timestamp::Timestamp;

/// Reset only counters from an earlier UTC day. An exhausted budget resumes
/// only after its cost day rolls over; explicitly paused/stopped loops stay put.
pub fn reset_daily(
    config: &Config,
    tenant: &str,
    now: &Timestamp,
    limit: u32,
) -> Result<usize, Error> {
    if tenant.is_empty()
        || tenant.len() > 1024
        || tenant.contains('\0')
        || !(1..=100).contains(&limit)
    {
        return Err(Error::Invalid);
    }
    let mut connection = Session::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let changed = rows(
        &mut connection,
        include_str!("../../sql/reset_loop_daily.sql"),
        &[
            Some(tenant),
            Some(&now.isoformat()),
            Some(&limit.to_string()),
        ],
    )?
    .len();
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(changed)
}

/// Close stale iterations that cannot produce completion feedback. Pending,
/// running, completed and failed tasks remain owned by execution/reconciliation.
/// No loop state, counters, cost or task row is changed by orphan recovery.
pub fn recover_orphans(
    config: &Config,
    tenant: &str,
    now: &Timestamp,
    limit: u32,
) -> Result<usize, Error> {
    if tenant.is_empty()
        || tenant.len() > 1024
        || tenant.contains('\0')
        || !(1..=100).contains(&limit)
    {
        return Err(Error::Invalid);
    }
    let mut connection = Session::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let changed = rows(
        &mut connection,
        include_str!("../../sql/recover_loop_orphans.sql"),
        &[
            Some(tenant),
            Some(&now.isoformat()),
            Some(&limit.to_string()),
        ],
    )?
    .len();
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(changed)
}
