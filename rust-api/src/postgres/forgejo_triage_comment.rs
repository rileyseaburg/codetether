//! Single-attempt triage explanation delivery. The reservation commits before
//! remote I/O; an uncertain reservation permits only exact-body reconciliation.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_triage_intent,
    usage::Config,
};
use crate::{
    forgejo::{client::Client, comments::TriageComment, issue_closure::State, publisher},
    json::{Object, Value},
};
fn remote(error: publisher::Error) -> Error {
    match error {
        publisher::Error::Invalid => Error::Invalid,
        publisher::Error::Unavailable => Error::Unavailable,
        publisher::Error::OutcomeUnknown => Error::OutcomeUnknown,
    }
}
fn number(row: &Object, key: &str) -> Result<Option<u64>, Error> {
    match row.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(Some(n.as_str().parse().map_err(|_| Error::Unavailable)?)),
        _ => Err(Error::Unavailable),
    }
}
pub fn deliver(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let (intent, snapshot) =
        forgejo_triage_intent::freeze_on(&mut c, b, key, target, &mut authorize)?;
    let comment = TriageComment::from_recorded(
        &intent.code_task,
        intent.comment.as_deref().ok_or(Error::Conflict)?,
    )
    .map_err(|_| Error::Conflict)?;
    let attempt = snapshot.state.attempt().to_string();
    let args = [
        Some(b.tenant),
        Some(b.repository),
        Some(key),
        Some(attempt.as_str()),
    ];
    let existing = one(
        &mut c,
        "SELECT to_jsonb(t) FROM forgejo_triage_comments t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint FOR UPDATE",
        &args,
    )?;
    let fresh = existing.is_none();
    if let Some(row) = existing {
        if let Some(id) = number(&row, "comment_id")? {
            command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
            return Ok(id);
        }
    } else {
        c.query("INSERT INTO forgejo_triage_comments(tenant_id,repository,delivery_key,attempt) VALUES($1,$2,$3,$4::bigint)",&args).map_err(|_|Error::Unavailable)?;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    // Reacquire current workflow/task authorization after the durable boundary.
    // These locks remain held through the provider call and receipt write.
    let (current, now) = forgejo_triage_intent::freeze_on(&mut c, b, key, target, &mut authorize)?;
    if current != intent || now.state.attempt() != snapshot.state.attempt() {
        return Err(Error::Conflict);
    }
    let row=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_triage_comments t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint FOR UPDATE",&args)?.ok_or(Error::Conflict)?;
    if let Some(id) = number(&row, "comment_id")? {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(id);
    }
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let creation=one(&mut c,"SELECT jsonb_build_object('remote',remote_task_id) FROM forgejo_task_creation WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&args[..3])?.ok_or(Error::Conflict)?;
    let client = Client::new(
        target.address,
        target.token,
        b.repository,
        number(&creation, "remote")?.ok_or(Error::Conflict)?,
    )
    .map_err(remote)?;
    let mut denied = None;
    let mut check = || {
        authorize(&workspace).map_err(|e| {
            denied = Some(e);
            publisher::Error::Unavailable
        })
    };
    let result = (|| {
        if let Some(duplicate) = intent.duplicate
            && client.observe_issue(duplicate, &mut check)? != State::Open
        {
            return Err(publisher::Error::Unavailable);
        }
        match client.find_triage_comment(intent.issue, &comment, &mut check)? {
            Some(id) => Ok(id),
            None if fresh => client.create_triage_comment(intent.issue, &comment, &mut check),
            None => Err(publisher::Error::OutcomeUnknown),
        }
    })();
    if let Some(error) = denied {
        return Err(error);
    }
    let id = result.map_err(remote)?;
    if id == 0 || id > i64::MAX as u64 {
        return Err(Error::OutcomeUnknown);
    }
    authorize(&workspace)?;
    c.query("UPDATE forgejo_triage_comments SET comment_id=$5::bigint,confirmed_at=NOW() WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint",&[args[0],args[1],args[2],args[3],Some(&id.to_string())]).map_err(|_|Error::OutcomeUnknown)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(id)
}
