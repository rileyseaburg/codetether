//! Durable single-attempt terminal comments. An uncertain attempt is read-only
//! on every subsequent invocation; absence alone never permits another POST.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_transcript::Binding,
    usage::Config,
};
use crate::{
    forgejo::{client::Client, comments::TerminalComment, publisher},
    json::{Object, Value},
};
use std::net::SocketAddr;

pub struct Destination<'a> {
    pub binding: Binding<'a>,
    pub address: SocketAddr,
    pub issue: u64,
}
fn remote(error: publisher::Error) -> Error {
    match error {
        publisher::Error::Invalid => Error::Invalid,
        publisher::Error::Unavailable => Error::Unavailable,
        publisher::Error::OutcomeUnknown => Error::OutcomeUnknown,
    }
}
fn authorized_task(
    config: &Config,
    destination: &Destination<'_>,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Object, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let task = task(&mut c, destination)?;
    authorize(&task)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(task)
}
fn task(c: &mut super::Session, d: &Destination<'_>) -> Result<Object, Error> {
    let t = one(
        c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(d.binding.task), Some(d.binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    if !matches!(
        text(&t, "status")?,
        Some("completed" | "failed" | "cancelled")
    ) {
        return Err(Error::Conflict);
    }
    let Some(Value::Object(m)) = t.get("metadata") else {
        return Err(Error::Invalid);
    };
    let number = |key| match m.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    };
    if text(m, "source")? != Some("forgejo-webhook")
        || text(m, "repo")? != Some(d.binding.repository)
        || number("forgejo_agent_task_id") != Some(d.binding.remote_task)
        || number("issue_number")
            .filter(|n| *n > 0)
            .or_else(|| number("pr_number"))
            != Some(d.issue)
        || !matches!(
            m.get("temporal_orchestrated"),
            None | Some(Value::Bool(false))
        )
    {
        return Err(Error::Forbidden);
    }
    Ok(t)
}
/// The callback must verify the service identity and authorize tasks:write for
/// the supplied current task. Destination comes from trusted integration config.
pub fn deliver(
    config: &Config,
    destination: &Destination<'_>,
    token: &str,
    comment: &TerminalComment,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    let d = destination;
    if !comment.is_for_task(d.binding.task) {
        return Err(Error::Invalid);
    }
    if d.issue == 0 || d.issue > i64::MAX as u64 || d.binding.remote_task > i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    let client = Client::new(
        d.address,
        token,
        d.binding.repository,
        d.binding.remote_task,
    )
    .map_err(remote)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let current = task(&mut c, d)?;
    authorize(&current)?;
    let existing = one(
        &mut c,
        "SELECT to_jsonb(j) FROM forgejo_terminal_deliveries j WHERE tenant_id=$1 AND task_id=$2 FOR UPDATE",
        &[Some(d.binding.tenant), Some(d.binding.task)],
    )?;
    let fresh = existing.is_none();
    if let Some(j) = existing {
        if text(&j, "repository")? != Some(d.binding.repository)
            || text(&j, "gateway")? != Some(d.address.to_string().as_str())
            || text(&j, "body")? != Some(comment.body())
            || j.get("issue_number") != Some(&Value::from(d.issue))
            || j.get("remote_task_id") != Some(&Value::from(d.binding.remote_task))
        {
            return Err(Error::Conflict);
        }
        if let Some(Value::Number(id)) = j.get("comment_id") {
            let id = id.as_str().parse().map_err(|_| Error::Unavailable)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            return Ok(id);
        }
    } else {
        c.query("INSERT INTO forgejo_terminal_deliveries(tenant_id,task_id,repository,remote_task_id,issue_number,gateway,body,state) VALUES($1,$2,$3,$4::bigint,$5::bigint,$6,$7,'posting')",&[Some(d.binding.tenant),Some(d.binding.task),Some(d.binding.repository),Some(&d.binding.remote_task.to_string()),Some(&d.issue.to_string()),Some(&d.address.to_string()),Some(comment.body())]).map_err(|_|Error::Unavailable)?;
    }
    authorize(&current)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let mut denied = None;
    let mut check = || match authorized_task(config, d, &mut authorize) {
        Ok(_) => Ok(()),
        Err(e) => {
            denied = Some(e);
            Err(publisher::Error::Unavailable)
        }
    };
    let result = client
        .find_terminal_comment(d.issue, comment, &mut check)
        .and_then(|found| match found {
            Some(id) => Ok(id),
            None if fresh => client.create_terminal_comment(d.issue, comment, &mut check),
            None => Err(publisher::Error::OutcomeUnknown),
        });
    if let Some(e) = denied {
        return Err(e);
    }
    let id = result.map_err(remote)?;
    if id > i64::MAX as u64 {
        return Err(Error::OutcomeUnknown);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let current = task(&mut c, d)?;
    authorize(&current)?;
    one(&mut c,"WITH j AS (UPDATE forgejo_terminal_deliveries SET state='delivered',comment_id=$3::bigint,updated_at=NOW() WHERE tenant_id=$1 AND task_id=$2 AND (comment_id IS NULL OR comment_id=$3::bigint) RETURNING task_id) SELECT to_jsonb(j) FROM j",&[Some(d.binding.tenant),Some(d.binding.task),Some(&id.to_string())])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(id)
}

/// Render a terminal notification from the current task, then use durable delivery.
/// Active tasks and Temporal-owned stages have no standalone terminal comment.
pub fn publish(
    config: &Config,
    destination: &Destination<'_>,
    token: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<u64>, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let current = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
        &[
            Some(destination.binding.task),
            Some(destination.binding.tenant),
        ],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&current)?;
    let recorded = one(
        &mut c,
        "SELECT jsonb_build_object('body',body) FROM forgejo_terminal_deliveries WHERE tenant_id=$1 AND task_id=$2",
        &[
            Some(destination.binding.tenant),
            Some(destination.binding.task),
        ],
    )?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    let status = text(&current, "status")?.ok_or(Error::Invalid)?;
    if !matches!(status, "completed" | "failed" | "cancelled") {
        return Ok(None);
    }
    let Some(Value::Object(metadata)) = current.get("metadata") else {
        return Err(Error::Invalid);
    };
    if !matches!(
        metadata.get("temporal_orchestrated"),
        None | Some(Value::Bool(false))
    ) {
        return Ok(None);
    }
    let message = if status == "completed" {
        "## CodeTether task\n\nThe worker reported completion. This alone does not prove that changes were pushed or that CI succeeded.".to_owned()
    } else {
        format!("## CodeTether task\n\nTask ended with status `{status}`.")
    };
    let mut footer = format!("{message}\n\nTask: `{}`", destination.binding.task);
    if let Some(url) = crate::forgejo::session_link::from_env(&current) {
        footer.push_str(&format!(" · [View session]({url})"));
    }
    let comment = if let Some(recorded) = recorded {
        TerminalComment::from_recorded(
            destination.binding.task,
            text(&recorded, "body")?.ok_or(Error::Unavailable)?,
        )
    } else {
        TerminalComment::new(destination.binding.task, &footer)
    }
    .map_err(remote)?;
    deliver(config, destination, token, &comment, |task| {
        authorize(task)?;
        if text(task, "status")? != Some(status) {
            return Err(Error::Conflict);
        }
        Ok(())
    })
    .map(Some)
}
