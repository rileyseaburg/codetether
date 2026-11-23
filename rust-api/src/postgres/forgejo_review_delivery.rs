//! Durable PR reviews. Uncertain attempts are read-only on later invocations.
//! A confirmed own-PR rejection durably enables one COMMENT fallback attempt.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_transcript::Binding,
    usage::Config,
};
use crate::{
    forgejo::{
        client::Client,
        publisher,
        pull_reviews::{Posted, PullReview},
    },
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
    if text(&t, "status")? != Some("completed") {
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
        || number("pr_number") != Some(d.issue)
        || text(m, "workflow_stage")? != Some("review")
        || m.get("review_owner") == Some(&Value::Bool(true))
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

    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    let d = destination;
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
    let original = render(&current)?;
    let mut review = original.clone();
    let existing = one(
        &mut c,
        "SELECT to_jsonb(j) FROM forgejo_review_deliveries j WHERE tenant_id=$1 AND task_id=$2 FOR UPDATE",
        &[Some(d.binding.tenant), Some(d.binding.task)],
    )?;
    let mut fresh = existing.is_none();
    if let Some(j) = existing {
        if text(&j, "repository")? != Some(d.binding.repository)
            || text(&j, "gateway")? != Some(d.address.to_string().as_str())
            || text(&j, "body")? != Some(review.body())
            || text(&j, "head_sha")? != Some(review.head())
            || text(&j, "requested_event")? != Some(review.event())
            || j.get("issue_number") != Some(&Value::from(d.issue))
            || j.get("remote_task_id") != Some(&Value::from(d.binding.remote_task))
        {
            return Err(Error::Conflict);
        }
        let event = text(&j, "event")?.ok_or(Error::Conflict)?;
        if event == "COMMENT" {
            review = review.as_comment();
        } else if event != review.event() {
            return Err(Error::Conflict);
        }
        if text(&j, "state")? == Some("comment_ready") {
            fresh = true;
            c.query("UPDATE forgejo_review_deliveries SET state='posting',updated_at=NOW() WHERE tenant_id=$1 AND task_id=$2",&[Some(d.binding.tenant),Some(d.binding.task)]).map_err(|_|Error::Unavailable)?;
        }
        if let Some(Value::Number(id)) = j.get("review_id") {
            let id = id.as_str().parse().map_err(|_| Error::Unavailable)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            return Ok(id);
        }
    } else {
        c.query("INSERT INTO forgejo_review_deliveries(tenant_id,task_id,repository,remote_task_id,issue_number,gateway,body,head_sha,requested_event,event,state) VALUES($1,$2,$3,$4::bigint,$5::bigint,$6,$7,$8,$9,$9,'posting')",&[Some(d.binding.tenant),Some(d.binding.task),Some(d.binding.repository),Some(&d.binding.remote_task.to_string()),Some(&d.issue.to_string()),Some(&d.address.to_string()),Some(review.body()),Some(review.head()),Some(review.event())]).map_err(|_|Error::Unavailable)?;
    }
    authorize(&current)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let mut denied = None;
    let mut bound_authorize = |task: &Object| {
        authorize(task)?;
        let current = render(task)?;
        if current.body() != original.body()
            || current.head() != original.head()
            || current.event() != original.event()
        {
            return Err(Error::Conflict);
        }
        Ok(())
    };
    let mut check = || match authorized_task(config, d, &mut bound_authorize) {
        Ok(_) => Ok(()),
        Err(e) => {
            denied = Some(e);
            Err(publisher::Error::Unavailable)
        }
    };
    let result = client
        .find_pull_review(d.issue, &review, &mut check)
        .and_then(|found| match found {
            Some(id) => Ok(Posted::Review(id)),
            None if fresh => client.create_pull_review(d.issue, &review, &mut check),
            None => Err(publisher::Error::OutcomeUnknown),
        });
    if let Some(e) = denied {
        return Err(e);
    }
    let outcome = result.map_err(remote)?;
    if outcome == Posted::OwnPullRejected {
        // Only a confirmed pre-write rejection permits another event attempt.
        let mut c = config.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let current = task(&mut c, d)?;
        bound_authorize(&current)?;
        one(&mut c,"WITH j AS (UPDATE forgejo_review_deliveries SET event='COMMENT',state='comment_ready',updated_at=NOW() WHERE tenant_id=$1 AND task_id=$2 AND state='posting' AND event=$3 AND review_id IS NULL RETURNING task_id) SELECT to_jsonb(j) FROM j",&[Some(d.binding.tenant),Some(d.binding.task),Some(original.event())])?.ok_or(Error::Conflict)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Err(Error::Unavailable);
    }
    let Posted::Review(id) = outcome else {
        unreachable!()
    };
    if id > i64::MAX as u64 {
        return Err(Error::OutcomeUnknown);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let current = task(&mut c, d)?;
    bound_authorize(&current)?;
    one(&mut c,"WITH j AS (UPDATE forgejo_review_deliveries SET state='delivered',review_id=$3::bigint,updated_at=NOW() WHERE tenant_id=$1 AND task_id=$2 AND event=$4 AND (review_id IS NULL OR review_id=$3::bigint) RETURNING task_id) SELECT to_jsonb(j) FROM j",&[Some(d.binding.tenant),Some(d.binding.task),Some(&id.to_string()),Some(review.event())])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(id)
}

fn render(task: &Object) -> Result<PullReview, Error> {
    let Some(Value::Object(m)) = task.get("metadata") else {
        return Err(Error::Invalid);
    };
    PullReview::new(
        text(task, "id")?.ok_or(Error::Invalid)?,
        text(m, "pr_head_sha")?.ok_or(Error::Invalid)?,
        text(task, "result")?.unwrap_or(""),
        text(task, "error")?.unwrap_or(""),
    )
    .map_err(remote)
}
