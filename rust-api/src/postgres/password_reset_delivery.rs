//! One durable reset-email delivery attempt. Never retries a sending attempt.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    json::Value,
    notifications::password_reset::{Error as SendError, Sender},
};

pub struct Scope {
    pub delivery: String,
    pub user: String,
    pub tenant: Option<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Idle,
    Accepted,
    Rejected,
    Superseded,
}

/// None authorizes scanning; Some authorizes the durable delivery owner. No
/// credential or email content is included in this policy context.
pub fn deliver_one(
    database: &Config,
    sender: &Sender,
    mut authorize: impl FnMut(Option<&Scope>) -> bool,
) -> Result<Outcome, Error> {
    if !authorize(None) {
        return Err(Error::Forbidden);
    }
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?;
    let candidate = one(
        &mut c,
        "SELECT jsonb_build_object('delivery',d.id,'user',d.user_id,'tenant',u.tenant_id) FROM password_reset_deliveries d JOIN users u ON u.id=d.user_id WHERE d.phase='queued' ORDER BY d.created_at,d.id LIMIT 1 FOR UPDATE OF d SKIP LOCKED",
        &[],
    )?;
    let Some(candidate) = candidate else {
        return Ok(Outcome::Idle);
    };
    let scope = Scope {
        delivery: text(&candidate, "delivery")?
            .ok_or(Error::Unavailable)?
            .into(),
        user: text(&candidate, "user")?.ok_or(Error::Unavailable)?.into(),
        tenant: text(&candidate, "tenant")?.map(str::to_owned),
    };
    if !authorize(Some(&scope)) {
        return Err(Error::Forbidden);
    }
    one(&mut c,"WITH changed AS (UPDATE password_reset_deliveries SET phase='sending',updated_at=clock_timestamp() WHERE id=$1 AND phase='queued' RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&scope.delivery)])?.ok_or(Error::Conflict)?;
    if !authorize(Some(&scope)) {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    // Same lock order as token issuance: user first, then delivery. The user
    // lock stays held across the bounded HTTP exchange to prevent token races.
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch(
        "SET LOCAL statement_timeout='15s'; SET LOCAL idle_in_transaction_session_timeout='30s'",
    )
    .map_err(|_| Error::Unavailable)?;
    let user = one(
        &mut c,
        "SELECT jsonb_build_object('tenant',tenant_id) FROM users WHERE id=$1 FOR SHARE",
        &[Some(&scope.user)],
    )?
    .ok_or(Error::Conflict)?;
    if text(&user, "tenant")? != scope.tenant.as_deref() || !authorize(Some(&scope)) {
        return Err(Error::Forbidden);
    }
    let row=one(&mut c,"SELECT jsonb_build_object('recipient',d.recipient,'token',u.password_reset_token,'current',d.recipient=u.email AND d.expires_at=u.password_reset_expires AND d.token_sha256=encode(digest(u.password_reset_token,'sha256'),'hex') AND d.expires_at>clock_timestamp()) FROM password_reset_deliveries d JOIN users u ON u.id=d.user_id WHERE d.id=$1 AND d.user_id=$2 AND d.phase='sending' FOR UPDATE OF d",&[Some(&scope.delivery),Some(&scope.user)])?.ok_or(Error::Conflict)?;
    let (phase, outcome) = if row.get("current") != Some(&Value::Bool(true)) {
        ("superseded", Outcome::Superseded)
    } else {
        let recipient = text(&row, "recipient")?.ok_or(Error::Unavailable)?;
        let token = text(&row, "token")?.ok_or(Error::Unavailable)?;
        let sent=sender.send(recipient,token,&scope.delivery,|| {
            authorize(Some(&scope)) && one(&mut c,"SELECT jsonb_build_object('valid',true) FROM password_reset_deliveries WHERE id=$1 AND expires_at>clock_timestamp()",&[Some(&scope.delivery)]).is_ok_and(|row|row.is_some())
        });
        match sent {
            Ok(()) => ("sent", Outcome::Accepted),
            Err(SendError::Rejected | SendError::Invalid) => ("rejected", Outcome::Rejected),
            Err(SendError::Forbidden) => return Err(Error::Forbidden),
            Err(SendError::OutcomeUnknown) => return Err(Error::OutcomeUnknown),
        }
    };
    if !authorize(Some(&scope)) {
        return Err(Error::OutcomeUnknown);
    }
    one(&mut c,"WITH changed AS (UPDATE password_reset_deliveries SET phase=$2,updated_at=clock_timestamp() WHERE id=$1 AND phase='sending' RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&scope.delivery),Some(phase)]).map_err(|_|Error::OutcomeUnknown)?.ok_or(Error::OutcomeUnknown)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(outcome)
}
