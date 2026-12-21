//! Tenant-scoped durable agent-trigger plans. Caller must authorize the exact
//! scope before every operation. Admission shares the task-creation transaction.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::json::{self, Object, Value};
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub tenant: &'a str,
    pub user: &'a str,
    pub workspace: &'a str,
    pub key: &'a str,
}
impl Scope<'_> {
    fn valid(&self) -> bool {
        [self.tenant, self.user, self.workspace, self.key]
            .iter()
            .all(|s| valid(s))
    }
}
fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Admitted,
    Provisioning,
    Provisioned,
    Publishing,
    Published,
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::Provisioning => "provisioning",
            Self::Provisioned => "provisioned",
            Self::Publishing => "publishing",
            Self::Published => "published",
        }
    }
    fn next(self) -> Option<Self> {
        match self {
            Self::Admitted => Some(Self::Provisioning),
            Self::Provisioning => Some(Self::Provisioned),
            Self::Provisioned => Some(Self::Publishing),
            Self::Publishing => Some(Self::Published),
            Self::Published => None,
        }
    }
}
pub struct Plan<'a> {
    pub scope: Scope<'a>,
    pub task: &'a str,
    pub session: &'a str,
    pub intent: &'a Object,
    pub plan: &'a Object,
}
pub struct Admission {
    pub inserted: bool,
    pub record: Object,
}
fn encoded(value: &Object) -> Result<String, Error> {
    let value = json::encode(&Value::Object(value.clone()));
    if value.len() > 1024 * 1024 {
        Err(Error::Invalid)
    } else {
        Ok(value)
    }
}
/// Stores generated identifiers and resolved templates only on first admission.
/// Replays return the original plan; changed intent or scope cannot replace it.
/// Errors require rollback of the caller's entire transaction.
pub fn admit(c: &mut Session, p: Plan<'_>) -> Result<Admission, Error> {
    if !p.scope.valid() || !valid(p.task) || !valid(p.session) {
        return Err(Error::Invalid);
    }
    one(c, "SELECT jsonb_build_object('transaction',true)", &[])?;
    let intent = encoded(p.intent)?;
    let plan = encoded(p.plan)?;
    let s = p.scope;
    // Admission also writes the current-session pointer; take its write lock
    // before the operation lock so concurrent admissions cannot upgrade shared locks.
    if one(c,"SELECT jsonb_build_object('id',w.id) FROM workspaces w JOIN users u ON u.tenant_id=w.tenant_id WHERE w.id=$1 AND w.tenant_id=$2 AND u.id=$3 FOR UPDATE OF w",&[Some(s.workspace),Some(s.tenant),Some(s.user)])?.is_none(){return Err(Error::Forbidden);}
    if one(c,"SELECT jsonb_build_object('blocked',true) FROM knative_cleanup_operations WHERE tenant_id=$1 AND workspace_id=$2 AND session_id=$3 AND phase<>'completed' LIMIT 1",&[Some(s.tenant),Some(s.workspace),Some(p.session)])?.is_some(){return Err(Error::Conflict);}
    let inserted=c.query("INSERT INTO agent_trigger_operations(tenant_id,user_id,workspace_id,operation_key,task_id,session_id,intent,plan) VALUES($1,$2,$3,$4,$5,$6,$7::jsonb,$8::jsonb) ON CONFLICT DO NOTHING",&[Some(s.tenant),Some(s.user),Some(s.workspace),Some(s.key),Some(p.task),Some(p.session),Some(&intent),Some(&plan)]).map_err(|_|Error::Unavailable)?.command=="INSERT 0 1";
    let row=one(c,"SELECT to_jsonb(o) FROM agent_trigger_operations o WHERE tenant_id=$1 AND user_id=$2 AND workspace_id=$3 AND operation_key=$4 FOR UPDATE",&[Some(s.tenant),Some(s.user),Some(s.workspace),Some(s.key)])?.ok_or(Error::Conflict)?;
    if row.get("intent") != Some(&Value::Object(p.intent.clone())) {
        return Err(Error::Conflict);
    }
    Ok(Admission {
        inserted,
        record: row,
    })
}
pub fn inspect(config: &Config, s: Scope<'_>) -> Result<Option<Object>, Error> {
    if !s.valid() {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let result = one(
        &mut c,
        "SELECT to_jsonb(o) FROM agent_trigger_operations o WHERE tenant_id=$1 AND user_id=$2 AND workspace_id=$3 AND operation_key=$4",
        &[Some(s.tenant), Some(s.user), Some(s.workspace), Some(s.key)],
    )?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(result)
}
/// Compare-and-set each stage; persist Provisioning/Publishing before I/O and
/// its completed stage after verified receipts. Exactly one caller can advance.
pub fn advance(
    config: &Config,
    s: Scope<'_>,
    from: Phase,
    to: Phase,
    receipt: &Object,
) -> Result<(), Error> {
    if !s.valid() || from.next() != Some(to) {
        return Err(Error::Invalid);
    }
    if to == Phase::Provisioned
        && ["service_uid", "trigger_uid"]
            .iter()
            .any(|key| !matches!(receipt.get(*key), Some(Value::String(value)) if valid(value)))
    {
        return Err(Error::Invalid);
    }
    if to == Phase::Published
        && !matches!(receipt.get("broker_status"), Some(Value::Number(value)) if value.as_str().parse::<u16>().is_ok_and(|status| (200..300).contains(&status)))
    {
        return Err(Error::Invalid);
    }
    let receipt = encoded(receipt)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    let result=c.query("UPDATE agent_trigger_operations SET phase=$6,receipts=receipts||jsonb_build_object($6::text,$7::jsonb),updated_at=NOW()
        WHERE tenant_id=$1 AND user_id=$2 AND workspace_id=$3 AND operation_key=$4 AND status='running' AND phase=$5
        AND ($6::text NOT IN ('provisioning','publishing') OR EXISTS (
            SELECT 1 FROM tenants WHERE id=$1 AND NOT sessions_stopped FOR SHARE))
        AND EXISTS(SELECT 1 FROM tasks t WHERE t.id=agent_trigger_operations.task_id AND t.tenant_id=agent_trigger_operations.tenant_id AND t.workspace_id=agent_trigger_operations.workspace_id AND ($6::text<>'publishing' OR t.status IN ('pending','queued')))",&[Some(s.tenant),Some(s.user),Some(s.workspace),Some(s.key),Some(from.name()),Some(to.name()),Some(&receipt)]).map_err(|_|Error::OutcomeUnknown)?;
    updated(result)
}
pub fn mark_unknown(config: &Config, s: Scope<'_>) -> Result<(), Error> {
    if !s.valid() {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    updated(c.query("UPDATE agent_trigger_operations SET status='unknown',updated_at=NOW() WHERE tenant_id=$1 AND user_id=$2 AND workspace_id=$3 AND operation_key=$4 AND status='running'",&[Some(s.tenant),Some(s.user),Some(s.workspace),Some(s.key)]).map_err(|_|Error::OutcomeUnknown)?)
}
/// Final result may be recovered after a recorded publish acknowledgement;
/// unknown provisioning/publishing stages must be reconciled separately.
pub fn finish(config: &Config, s: Scope<'_>, result: &Object) -> Result<(), Error> {
    if !s.valid() {
        return Err(Error::Invalid);
    }
    let body = encoded(result)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    // Bind the response to the stored task/session, not caller-supplied IDs.
    let task = text(result, "task_id")?.ok_or(Error::Invalid)?;
    let session = text(result, "session_id")?.ok_or(Error::Invalid)?;
    updated(c.query("UPDATE agent_trigger_operations SET status='completed',result=$5::jsonb,updated_at=NOW() WHERE tenant_id=$1 AND user_id=$2 AND workspace_id=$3 AND operation_key=$4 AND phase='published' AND status IN ('running','unknown') AND task_id=$6 AND session_id=$7",&[Some(s.tenant),Some(s.user),Some(s.workspace),Some(s.key),Some(&body),Some(task),Some(session)]).map_err(|_|Error::OutcomeUnknown)?)
}
fn updated(result: super::ResultSet) -> Result<(), Error> {
    if result.command != "UPDATE 1" || result.transaction != Transaction::Idle {
        Err(Error::Conflict)
    } else {
        Ok(())
    }
}
