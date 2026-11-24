//! Durable issue closure and atomic triage completion. A reserved close is never
//! blindly repeated: retries observe the issue's state and await reconciliation.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_prepare_observation::Observed,
    forgejo_triage_intent,
    forgejo_workflow_journal::{self as journal, Delivery},
    usage::Config,
};
use crate::{
    forgejo::{
        client::Client,
        issue_closure::State,
        publisher,
        workflow::{Event, Phase},
    },
    json::{Object, Value},
};
pub fn deliver(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    if snapshot.state.phase() != &Phase::Triage {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed {
            snapshot,
            advanced: false,
        });
    }
    let (intent, snapshot) =
        forgejo_triage_intent::freeze_on(&mut c, b, key, target, &mut authorize)?;
    if intent.comment.is_none() || !matches!(intent.verdict.as_str(), "duplicate" | "not_needed") {
        return Err(Error::Conflict);
    }
    let attempt = snapshot.state.attempt().to_string();
    let args = [
        Some(b.tenant),
        Some(b.repository),
        Some(key),
        Some(attempt.as_str()),
    ];
    one(&mut c,"SELECT to_jsonb(t) FROM forgejo_triage_comments t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint AND comment_id IS NOT NULL FOR SHARE",&args)?.ok_or(Error::Conflict)?;
    let existing = one(
        &mut c,
        "SELECT to_jsonb(t) FROM forgejo_triage_closures t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint FOR UPDATE",
        &args,
    )?;
    let fresh = existing.is_none();
    if fresh {
        c.query("INSERT INTO forgejo_triage_closures(tenant_id,repository,delivery_key,attempt) VALUES($1,$2,$3,$4::bigint)",&args).map_err(|_|Error::Unavailable)?;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let (current, snapshot) =
        forgejo_triage_intent::freeze_on(&mut c, b, key, target, &mut authorize)?;
    if current != intent || snapshot.state.attempt().to_string() != attempt {
        return Err(Error::Conflict);
    }
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let creation=one(&mut c,"SELECT jsonb_build_object('remote',remote_task_id) FROM forgejo_task_creation WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&args[..3])?.ok_or(Error::Conflict)?;
    let remote = match creation.get("remote") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?,
        _ => return Err(Error::Conflict),
    };
    let client = Client::new(target.address, target.token, b.repository, remote)
        .map_err(|_| Error::Invalid)?;
    let mut denied = None;
    let mut check = || {
        authorize(&workspace).map_err(|error| {
            denied = Some(error);
            publisher::Error::Unavailable
        })
    };
    let result = (|| {
        match client.observe_issue(intent.issue, &mut check)? {
            // Desired state is observed; this does not claim who closed it.
            State::Closed => Ok(()),
            State::Missing => Err(publisher::Error::Unavailable),
            State::Open if !fresh => Err(publisher::Error::OutcomeUnknown),
            State::Open => {
                if let Some(duplicate) = intent.duplicate
                    && client.observe_issue(duplicate, &mut check)? != State::Open
                {
                    return Err(publisher::Error::Unavailable);
                }
                client.close_issue(intent.issue, &mut check)
            }
        }
    })();
    if let Some(error) = denied {
        return Err(error);
    }
    result.map_err(|error| match error {
        publisher::Error::Invalid => Error::Invalid,
        publisher::Error::Unavailable => Error::Unavailable,
        publisher::Error::OutcomeUnknown => Error::OutcomeUnknown,
    })?;
    authorize(&workspace)?;
    c.query("UPDATE forgejo_triage_closures SET confirmed_at=NOW() WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint",&args).map_err(|_|Error::OutcomeUnknown)?;
    let snapshot = journal::advance_on(
        &mut c,
        b,
        key,
        Some(Delivery {
            id: &format!("triage:{attempt}"),
            expected_revision: snapshot.revision,
            event: &Event::Triaged(intent.verdict),
        }),
        &mut authorize,
    )?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed {
        snapshot,
        advanced: true,
    })
}
