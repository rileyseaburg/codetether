//! Bounded internal timeout sweeps, scoped by a trusted scheduler tenant.
use super::{
    Transaction,
    execution_claim::{Error, command, rows},
    usage::Config,
};
use crate::{
    execution::{AgentTask, store::Publisher},
    timestamp::Timestamp,
};

#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub expired: usize,
    pub publication_failed: usize,
    pub loop_feedback_failed: usize,
    pub uncertain_feedback: bool,
}

/// Caller supplies an authoritative tenant and server time, not HTTP input.
/// Rows locked by another lifecycle transaction are left for a later sweep.
/// No publication occurs until the entire batch commit is confirmed.
pub fn sweep<P: Publisher>(
    config: &Config,
    tenant: &str,
    now: &Timestamp,
    limit: u32,
    publisher: &P,
) -> Result<Report, Error> {
    if tenant.is_empty()
        || tenant.len() > 1024
        || tenant.contains('\0')
        || !(1..=100).contains(&limit)
    {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect()
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let now_text = now.isoformat();
    let limit_text = limit.to_string();
    let changed = rows(
        &mut connection,
        include_str!("../../sql/expire_execution_runs.sql"),
        &[Some(tenant), Some(&now_text), Some(&limit_text)],
    )?;
    let tasks: Vec<_> = changed
        .iter()
        .map(|row| AgentTask::from_row(row, now).map_err(|_| Error::Unavailable))
        .collect::<Result<_, _>>()?;
    if tasks.len() > limit as usize {
        return Err(Error::Unavailable);
    }
    for task in &tasks {
        super::decision_audit::settle_task(&mut connection, tenant, task.id())?;
    }
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    drop(connection);
    let mut loop_feedback_failed = 0;
    let mut uncertain_feedback = false;
    for task in &tasks {
        match super::loop_completion::record(config, tenant, task, now) {
            Err(Error::OutcomeUnknown) => {
                loop_feedback_failed += 1;
                uncertain_feedback = true;
                break;
            }
            Err(_) => loop_feedback_failed += 1,
            Ok(_) => (),
        }
    }
    Ok(Report {
        expired: tasks.len(),
        loop_feedback_failed,
        uncertain_feedback,
        publication_failed: tasks
            .iter()
            .filter(|task| publisher.publish(task).is_err())
            .count(),
    })
}
