//! Durable notification attempts. This storage layer accepts an already-authorized
//! tenant; an application service must verify its credential and policy first.
//! No remote I/O occurs with a database lock held, and no error implies success.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{
    ids::Uuid,
    json::{Object, Value},
    timestamp::Timestamp,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Email,
    Webhook,
}
impl Channel {
    pub(super) fn sql(self, template: &str) -> String {
        let (prefix, destination) = match self {
            Self::Email => ("notification", "notify_email"),
            Self::Webhook => ("webhook", "notify_webhook_url"),
        };
        template
            .replace("{prefix}", prefix)
            .replace("{destination}", destination)
    }
}
/// Not constructible from a caller-provided receipt or JSON body.
/// Destinations and content may contain personal data; deliberately no Debug.
pub struct Claim {
    tenant: String,
    run: String,
    token: String,
    channel: Channel,
    destination: String,
    payload: Object,
}
impl Claim {
    pub fn channel(&self) -> Channel {
        self.channel
    }
    pub fn run_id(&self) -> &str {
        &self.run
    }
    pub fn destination(&self) -> &str {
        &self.destination
    }
    pub fn payload(&self) -> &Object {
        &self.payload
    }
}
#[derive(Clone, Copy)]
pub enum Outcome {
    Sent,
    Failed,
}

fn lock_task(connection: &mut super::Session, tenant: &str, run: &str) -> Result<(), Error> {
    one(connection,
        "SELECT jsonb_build_object('id',t.id) FROM tasks t JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE r.id=$2 AND t.tenant_id=$1 FOR SHARE OF t",
        &[Some(tenant),Some(run)])?.ok_or(Error::Forbidden)?;
    Ok(())
}
/// Claims at most three attempts, with a five-minute crash-recovery lease.
/// Missing/foreign runs fail closed; ineligible or already-sent runs return None.
pub fn claim(
    config: &Config,
    tenant: &str,
    run: &str,
    channel: Channel,
    now: &Timestamp,
) -> Result<Option<Claim>, Error> {
    if tenant.is_empty() || run.is_empty() || tenant.len() > 1024 || run.len() > 1024 {
        return Err(Error::Invalid);
    }
    let token = Uuid::generate().map_err(|_| Error::Unavailable)?.simple();
    let now = now.isoformat();
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    lock_task(&mut connection, tenant, run)?;
    let payload = one(
        &mut connection,
        &channel.sql(include_str!("../../sql/claim_notification.sql")),
        &[Some(tenant), Some(run), Some(&now), Some(&token)],
    )?;
    let claimed = if let Some(payload) = payload {
        let Some(Value::String(destination)) = payload.get("destination") else {
            return Err(Error::Unavailable);
        };
        Some(Claim {
            tenant: tenant.into(),
            run: run.into(),
            token,
            channel,
            destination: destination.clone(),
            payload,
        })
    } else {
        None
    };
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(claimed)
}
/// Only the current claim can record a receipt. An expired attempt cannot
/// acknowledge a newer attempt; a changed destination also invalidates it.
/// Retry delay is 60s, then 300s; failure of attempt three is terminal.
pub fn finish(
    config: &Config,
    claim: &Claim,
    outcome: Outcome,
    now: &Timestamp,
) -> Result<(), Error> {
    let now = now.isoformat();
    let Some(Value::String(status)) = claim.payload.get("status") else {
        return Err(Error::Invalid);
    };
    let Some(Value::String(task)) = claim.payload.get("task_id") else {
        return Err(Error::Invalid);
    };
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    lock_task(&mut connection, &claim.tenant, &claim.run)?;
    let receipt = one(
        &mut connection,
        &claim
            .channel
            .sql(include_str!("../../sql/finish_notification.sql")),
        &[
            Some(&claim.tenant),
            Some(&claim.run),
            Some(&claim.token),
            Some(&claim.destination),
            Some(if matches!(outcome, Outcome::Sent) {
                "true"
            } else {
                "false"
            }),
            Some(&now),
            Some(status),
            Some(task),
        ],
    )?;
    receipt.ok_or(Error::Conflict)?;
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}

/// Recheck ownership, destination, state and unexpired lease immediately before
/// remote I/O. This cannot make a remote provider part of the database transaction.
pub fn validate(config: &Config, claim: &Claim, now: &Timestamp) -> Result<(), Error> {
    let now = now.isoformat();
    let Some(Value::String(status)) = claim.payload.get("status") else {
        return Err(Error::Invalid);
    };
    let Some(Value::String(task)) = claim.payload.get("task_id") else {
        return Err(Error::Invalid);
    };
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    lock_task(&mut connection, &claim.tenant, &claim.run)?;
    one(&mut connection,&claim.channel.sql(
        "SELECT jsonb_build_object('id',id) FROM task_runs WHERE tenant_id=$1 AND id=$2 AND {prefix}_status='pending' AND {prefix}_claim_id=$3 AND {destination}=$4 AND status=$5 AND task_id=$6 AND {prefix}_claimed_at > $7::timestamptz - INTERVAL '5 minutes' AND {prefix}_claimed_at <= $7::timestamptz"),
        &[Some(&claim.tenant),Some(&claim.run),Some(&claim.token),Some(&claim.destination),Some(status),Some(task),Some(&now)])?.ok_or(Error::Conflict)?;
    command(&mut connection, "ROLLBACK", Transaction::Idle)
}
