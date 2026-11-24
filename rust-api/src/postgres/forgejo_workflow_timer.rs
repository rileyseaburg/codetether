//! Durable retry-window expiry. The database clock and committed finalization
//! receipt determine the deadline, so process restarts cannot reset the window.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    forgejo_issue_inbox::Binding,
    forgejo_prepare_observation::Observed,
    forgejo_workflow_journal::{self as journal, Delivery},
    usage::Config,
};
use crate::{
    forgejo::workflow::{Event, Phase},
    json::{Object, Value},
};
pub fn expire_retry(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    let mut advanced = false;
    if snapshot.state.phase() == &Phase::AwaitRetry {
        // State replay establishes that the most recent Finalized event belongs
        // to this waiting attempt. Other signals never extend its deadline.
        let receipt=one(&mut c,"SELECT jsonb_build_object('due',received_at + interval '168 hours' <= clock_timestamp()) FROM forgejo_workflow_events WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND payload='[\"finalized\"]'::jsonb ORDER BY revision DESC LIMIT 1",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
        match receipt.get("due") {
            Some(Value::Bool(true)) => {
                snapshot = journal::advance_on(
                    &mut c,
                    b,
                    key,
                    Some(Delivery {
                        id: &format!("retry-expired:{}", snapshot.state.attempt()),
                        expected_revision: snapshot.revision,
                        event: &Event::RetryWindowElapsed,
                    }),
                    &mut authorize,
                )?;
                advanced = true;
            }
            Some(Value::Bool(false)) => (),
            _ => return Err(Error::Unavailable),
        }
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed { snapshot, advanced })
}

/// Transition an overdue admitted stage to cancellation. Expiry never claims
/// that the worker has stopped; cancellation still needs acknowledgement.
pub fn expire_stage(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    let mut advanced = false;
    if matches!(snapshot.state.phase(), Phase::Wait(_)) {
        let active = snapshot.state.active_task().to_owned();
        let admitted = crate::json::encode(&Event::Dispatched(active.clone()).to_value());
        let receipt=one(&mut c,"SELECT jsonb_build_object('due',received_at + interval '168 hours' <= clock_timestamp()) FROM forgejo_workflow_events WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND payload=$4::jsonb ORDER BY revision DESC LIMIT 1",&[Some(b.tenant),Some(b.repository),Some(key),Some(&admitted)])?.ok_or(Error::Conflict)?;
        match receipt.get("due") {
            Some(Value::Bool(true)) => {
                snapshot = journal::advance_on(
                    &mut c,
                    b,
                    key,
                    Some(Delivery {
                        // Task IDs can consume the entire event-ID budget, so bind
                        // the timer to the current revision instead of concatenation.
                        id: &format!(
                            "stage-expired:{}:{}",
                            snapshot.state.attempt(),
                            snapshot.revision
                        ),
                        expected_revision: snapshot.revision,
                        event: &Event::StageTimedOut,
                    }),
                    &mut authorize,
                )?;
                advanced = true;
            }
            Some(Value::Bool(false)) => (),
            _ => return Err(Error::Unavailable),
        }
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed { snapshot, advanced })
}
