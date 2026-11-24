//! Resolve triage from saved intent and fresh provider evidence. Closure-worthy
//! decisions remain pending until their comment and close effects are delivered.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_triage_intent::{self, Intent},
    forgejo_workflow_journal::{self as journal, Delivery, Snapshot},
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
#[derive(Debug, PartialEq, Eq)]
pub struct Resolution {
    pub snapshot: Snapshot,
    pub advanced: bool,
    pub closure: Option<Intent>,
}
/// Repeatable resolution. The saved verdict does not by itself permit skipping
/// review: a close verdict stays in Triage until confirmed remote effects exist.
pub fn resolve(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Resolution, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let current = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    if current.state.phase() != &Phase::Triage {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Resolution {
            snapshot: current,
            advanced: false,
            closure: None,
        });
    }
    let (intent, mut snapshot) =
        forgejo_triage_intent::freeze_on(&mut c, b, key, target, &mut authorize)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let mut proceed = intent.verdict == "proceed";
    // Once a close is reserved, reconcile that effect before considering any
    // changed duplicate state; otherwise an uncertain close could be abandoned.
    let closing=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_triage_closures t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint",&[Some(b.tenant),Some(b.repository),Some(key),Some(&snapshot.state.attempt().to_string())])?.is_some();
    if let Some(number) = intent.duplicate
        && !closing
    {
        let creation=one(&mut c,"SELECT jsonb_build_object('remote',remote_task_id) FROM forgejo_task_creation WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
        let remote = match creation.get("remote") {
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?,
            _ => return Err(Error::Conflict),
        };
        let client = Client::new(target.address, target.token, b.repository, remote)
            .map_err(|_| Error::Invalid)?;
        let mut denied = None;
        let observed = client.observe_issue(number, || {
            authorize(&workspace).map_err(|error| {
                denied = Some(error);
                publisher::Error::Unavailable
            })
        });
        if let Some(error) = denied {
            return Err(error);
        }
        // Missing/closed duplicates follow the legacy review path. Unavailable
        // evidence defers resolution and never silently changes the decision.
        proceed = match observed.map_err(|_| Error::Unavailable)? {
            State::Open => false,
            State::Closed | State::Missing => true,
        };
    }
    authorize(&workspace)?;
    let closure = if proceed {
        snapshot = journal::advance_on(
            &mut c,
            b,
            key,
            Some(Delivery {
                id: &format!("triage:{}", snapshot.state.attempt()),
                expected_revision: snapshot.revision,
                event: &Event::Triaged("proceed".into()),
            }),
            &mut authorize,
        )?;
        None
    } else {
        Some(intent)
    };
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Resolution {
        snapshot,
        advanced: proceed,
        closure,
    })
}
