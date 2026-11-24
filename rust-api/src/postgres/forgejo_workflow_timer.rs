//! Database-backed stage and retry deadlines shared by issue and remediation workflows.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    forgejo_issue_inbox::Binding,
    forgejo_prepare_observation::Observed,
    forgejo_workflow_journal::{self as journal, Delivery, Snapshot},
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
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    expire(config, b, key, false, Deadline::Retry, authorize)
}
/// Expiry requests cancellation; it never claims a worker has stopped.
pub fn expire_stage(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    expire(config, b, key, false, Deadline::Stage, authorize)
}
pub fn expire_remediation_retry(
    config: &Config,
    b: &Binding<'_>,
    head: &str,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    expire(config, b, head, true, Deadline::Retry, authorize)
}
pub fn expire_remediation_stage(
    config: &Config,
    b: &Binding<'_>,
    head: &str,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    expire(config, b, head, true, Deadline::Stage, authorize)
}
#[derive(Clone, Copy)]
enum Deadline {
    Stage,
    Retry,
}
fn advance(
    c: &mut Session,
    b: &Binding<'_>,
    key: &str,
    remediation: bool,
    delivery: Option<Delivery<'_>>,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    if remediation {
        journal::advance_remediation_on(c, b, key, delivery, authorize)
    } else {
        journal::advance_on(c, b, key, delivery, authorize)
    }
}
fn expire(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    remediation: bool,
    deadline: Deadline,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut snapshot = advance(&mut c, b, key, remediation, None, &mut authorize)?;
    let waiting = match deadline {
        Deadline::Stage => matches!(snapshot.state.phase(), Phase::Wait(_)),
        Deadline::Retry => snapshot.state.phase() == &Phase::AwaitRetry,
    };
    let mut advanced = false;
    if waiting {
        // Replay identifies the event for this wait. Other signals and process
        // restarts cannot extend the deadline established by its stored receipt.
        let (origin, event, id) = match deadline {
            Deadline::Stage => (
                Event::Dispatched(snapshot.state.active_task().into()),
                Event::StageTimedOut,
                format!(
                    "stage-expired:{}:{}",
                    snapshot.state.attempt(),
                    snapshot.revision
                ),
            ),
            Deadline::Retry => (
                Event::Finalized,
                Event::RetryWindowElapsed,
                format!("retry-expired:{}", snapshot.state.attempt()),
            ),
        };
        let payload = crate::json::encode(&origin.to_value());
        let receipt=one(&mut c,"SELECT jsonb_build_object('due',received_at + interval '168 hours' <= clock_timestamp()) FROM forgejo_workflow_events WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND payload=$4::jsonb ORDER BY revision DESC LIMIT 1",&[Some(b.tenant),Some(b.repository),Some(key),Some(&payload)])?.ok_or(Error::Conflict)?;
        match receipt.get("due") {
            Some(Value::Bool(true)) => {
                let delivery = Delivery {
                    id: &id,
                    expected_revision: snapshot.revision,
                    event: &event,
                };
                snapshot = advance(&mut c, b, key, remediation, Some(delivery), &mut authorize)?;
                advanced = true;
            }
            Some(Value::Bool(false)) => (),
            _ => return Err(Error::Unavailable),
        }
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed { snapshot, advanced })
}
