//! Durable, ordered identity provisioning checkpoints. No uncertain write is
//! automatically retried; callers must reconcile before clearing unknown work.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    identity::spiffe::SpiffeId,
    json::{self, Value},
};
#[derive(Debug, PartialEq)]
pub enum Claim {
    New,
    Cached(Value),
    Published(Value),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Admitted,
    Workload,
    Keycloak,
    Bound,
    Publishing,
    Published,
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::Workload => "workload",
            Self::Keycloak => "keycloak",
            Self::Bound => "bound",
            Self::Publishing => "publishing",
            Self::Published => "published",
        }
    }
    fn next(self) -> Option<Self> {
        match self {
            Self::Admitted => Some(Self::Workload),
            Self::Workload => Some(Self::Keycloak),
            Self::Keycloak => Some(Self::Bound),
            Self::Bound => Some(Self::Publishing),
            Self::Publishing => Some(Self::Published),
            Self::Published => None,
        }
    }
}
fn valid(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= 255 && !s.chars().any(char::is_control)
}
/// `request` includes the approved policy snapshot and resolved configuration,
/// not merely the HTTP body. Authorization must precede even cached replay.
pub fn begin(
    config: &Config,
    actor: &str,
    id: &str,
    spiffe: &str,
    request: &Value,
) -> Result<Claim, Error> {
    if !valid(actor) || !valid(id) || !matches!(request, Value::Object(_)) {
        return Err(Error::Invalid);
    }
    SpiffeId::parse(spiffe).map_err(|_| Error::Invalid)?;
    let encoded = json::encode(request);
    if encoded.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    // INSERT's uniqueness checks serialize concurrent admission across both keys.
    let inserted=c.query("INSERT INTO agent_identity_operations(provisioning_id,actor_id,spiffe_id,request,status,phase) VALUES($1,$2,$3,$4::jsonb,'running','admitted') ON CONFLICT DO NOTHING",&[Some(id),Some(actor),Some(spiffe),Some(&encoded)]).map_err(|_|Error::Unavailable)?.command=="INSERT 0 1";
    let row = one(
        &mut c,
        "SELECT to_jsonb(o) FROM agent_identity_operations o WHERE provisioning_id=$1 FOR UPDATE",
        &[Some(id)],
    )?
    .ok_or(Error::Conflict)?;
    if text(&row, "actor_id")? != Some(actor)
        || text(&row, "spiffe_id")? != Some(spiffe)
        || row.get("request") != Some(request)
    {
        return Err(Error::Conflict);
    }
    let claim = if inserted {
        Claim::New
    } else if text(&row, "status")? == Some("completed") {
        Claim::Cached(
            row.get("result")
                .filter(|v| !matches!(v, Value::Null))
                .cloned()
                .ok_or(Error::Unavailable)?,
        )
    } else if text(&row, "phase")? == Some("published") {
        Claim::Published(row.get("state").cloned().ok_or(Error::Unavailable)?)
    } else {
        return Err(Error::Conflict);
    };
    command(&mut c, "COMMIT", Transaction::Idle)?;
    Ok(claim)
}
/// Advance exactly one step, preserving earlier checkpoint artifacts. Write
/// `Publishing` before sending the Forgejo POST, and `Published` after its ack.
pub fn checkpoint(
    config: &Config,
    id: &str,
    from: Phase,
    to: Phase,
    artifact: &Value,
) -> Result<(), Error> {
    if !valid(id) || from.next() != Some(to) || !matches!(artifact, Value::Object(_)) {
        return Err(Error::Invalid);
    }
    let encoded = json::encode(artifact);
    if encoded.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    let result=c.query("UPDATE agent_identity_operations SET phase=$3,state=state || jsonb_build_object($3::text,$4::jsonb),updated_at=NOW() WHERE provisioning_id=$1 AND status='running' AND phase=$2",&[Some(id),Some(from.name()),Some(to.name()),Some(&encoded)]).map_err(|_|Error::OutcomeUnknown)?;
    if result.command != "UPDATE 1" || result.transaction != Transaction::Idle {
        return Err(Error::Conflict);
    }
    Ok(())
}
pub fn finish(config: &Config, id: &str, result: &Value) -> Result<(), Error> {
    if !valid(id) || !matches!(result, Value::Object(_)) {
        return Err(Error::Invalid);
    }
    let encoded = json::encode(result);
    if encoded.len() > 65536 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    let updated=c.query("UPDATE agent_identity_operations SET status='completed',result=$2::jsonb,updated_at=NOW() WHERE provisioning_id=$1 AND status IN ('running','unknown') AND phase='published'",&[Some(id),Some(&encoded)]).map_err(|_|Error::OutcomeUnknown)?;
    if updated.command != "UPDATE 1" || updated.transaction != Transaction::Idle {
        return Err(Error::Conflict);
    }
    Ok(())
}
pub fn mark_unknown(config: &Config, id: &str) -> Result<(), Error> {
    if !valid(id) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    let updated=c.query("UPDATE agent_identity_operations SET status='unknown',updated_at=NOW() WHERE provisioning_id=$1 AND status='running'",&[Some(id)]).map_err(|_|Error::OutcomeUnknown)?;
    if updated.command != "UPDATE 1" || updated.transaction != Transaction::Idle {
        return Err(Error::Conflict);
    }
    Ok(())
}
