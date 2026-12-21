//! Durable cleanup admission; no external deletion is performed by this module.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub tenant: &'a str,
    pub workspace: &'a str,
    pub session: &'a str,
    pub key: &'a str,
}
pub struct Plan<'a> {
    pub orphan: bool,
    pub kube_address: &'a str,
    pub scope: Scope<'a>,
    pub namespace: &'a str,
    pub service_uid: Option<&'a str>,
    pub trigger_uid: Option<&'a str>,
    pub idle_before: &'a Timestamp,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Admitted,
    TriggerDeleting,
    TriggerAbsent,
    ServiceDeleting,
    Completed,
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::TriggerDeleting => "trigger_deleting",
            Self::TriggerAbsent => "trigger_absent",
            Self::ServiceDeleting => "service_deleting",
            Self::Completed => "completed",
        }
    }
    fn follows(self, from: Self) -> bool {
        matches!(
            (from, self),
            (Self::Admitted, Self::TriggerDeleting)
                | (Self::TriggerDeleting, Self::TriggerAbsent)
                | (Self::TriggerAbsent, Self::ServiceDeleting)
                | (Self::ServiceDeleting, Self::Completed)
        )
    }
}
fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
}
fn scope_valid(s: Scope<'_>) -> bool {
    [s.tenant, s.workspace, s.session, s.key]
        .iter()
        .all(|s| valid(s))
}
/// Caller obtains UIDs from verified Kubernetes observations and authorizes GC.
/// Workspace locking serializes admission with native trigger/task creation.
pub fn admit(
    config: &Config,
    p: Plan<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Object, Error> {
    let s = p.scope;
    let address = p
        .kube_address
        .parse::<std::net::SocketAddr>()
        .map_err(|_| Error::Invalid)?;
    if !address.ip().is_loopback() || address.port() == 0 || address.to_string() != p.kube_address {
        return Err(Error::Invalid);
    }
    if !scope_valid(s)
        || !valid(p.namespace)
        || p.service_uid.is_some_and(|s| !valid(s))
        || p.trigger_uid.is_some_and(|s| !valid(s))
    {
        return Err(Error::Invalid);
    }
    crate::knative_worker::Scope {
        namespace: p.namespace,
        session: s.session,
        tenant: s.tenant,
        workspace: s.workspace,
    }
    .service_name()
    .map_err(|_| Error::Invalid)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    lock_scope(&mut c, s, p.orphan)?;
    let old = one(
        &mut c,
        "SELECT to_jsonb(o) FROM knative_cleanup_operations o WHERE tenant_id=$1 AND workspace_id=$2 AND session_id=$3 AND operation_key=$4 FOR UPDATE",
        &[
            Some(s.tenant),
            Some(s.workspace),
            Some(s.session),
            Some(s.key),
        ],
    )?;
    let row = if let Some(mut old) = old {
        if (old.get("orphan") == Some(&Value::Bool(true)) && !p.orphan)
            || old.get("kube_address") != Some(&Value::String(p.kube_address.into()))
            || old.get("namespace") != Some(&Value::String(p.namespace.into()))
            || old.get("service_uid")
                != Some(
                    &p.service_uid
                        .map_or(Value::Null, |s| Value::String(s.into())),
                )
            || old.get("trigger_uid")
                != Some(
                    &p.trigger_uid
                        .map_or(Value::Null, |s| Value::String(s.into())),
                )
        {
            return Err(Error::Conflict);
        }
        if p.orphan && old.get("orphan") != Some(&Value::Bool(true)) {
            let r = c.query("UPDATE knative_cleanup_operations SET orphan=true,updated_at=NOW() WHERE tenant_id=$1 AND workspace_id=$2 AND session_id=$3 AND operation_key=$4", &[Some(s.tenant),Some(s.workspace),Some(s.session),Some(s.key)]).map_err(|_|Error::Unavailable)?;
            if r.command != "UPDATE 1" {
                return Err(Error::Conflict);
            }
            old.insert("orphan".into(), Value::Bool(true));
        }
        old
    } else {
        if !p.orphan {
            one(&mut c,"SELECT jsonb_build_object('id',id) FROM sessions WHERE id=$1 AND workspace_id=$2 AND (tenant_id=$3 OR tenant_id IS NULL) AND ((worker_status='terminated' AND knative_service_name IS NOT NULL) OR COALESCE(last_activity_at,updated_at,created_at)<$4::timestamptz) FOR UPDATE",&[Some(s.session),Some(s.workspace),Some(s.tenant),Some(&p.idle_before.isoformat())])?.ok_or(Error::Conflict)?;
        }

        // Conservative workspace-wide exclusion also catches older tasks without a session ID.
        if one(&mut c,"SELECT jsonb_build_object('blocked',true) WHERE EXISTS(SELECT 1 FROM tasks WHERE workspace_id=$1 AND tenant_id=$2 AND status IN ('pending','queued','assigned','running')) OR EXISTS(SELECT 1 FROM agent_trigger_operations WHERE workspace_id=$1 AND tenant_id=$2 AND status<>'completed') OR EXISTS(SELECT 1 FROM interactive_session_operations WHERE workspace_id=$1 AND tenant_id=$2 AND status<>'completed') OR EXISTS(SELECT 1 FROM knative_cleanup_operations WHERE workspace_id=$1 AND tenant_id=$2 AND session_id=$3 AND phase<>'completed')",&[Some(s.workspace),Some(s.tenant),Some(s.session)])?.is_some(){return Err(Error::Conflict);}
        one(&mut c,"WITH saved AS (INSERT INTO knative_cleanup_operations(tenant_id,workspace_id,session_id,operation_key,namespace,service_uid,trigger_uid,kube_address,orphan) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9::boolean) RETURNING *) SELECT to_jsonb(saved) FROM saved",&[Some(s.tenant),Some(s.workspace),Some(s.session),Some(s.key),Some(p.namespace),p.service_uid,p.trigger_uid,Some(p.kube_address),Some(if p.orphan {"true"} else {"false"})])?.ok_or(Error::Unavailable)?
    };
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(row)
}
/// Persist deleting phases before network I/O. Completed requires both resources
/// to have been confirmed absent; callers must never infer absence from acceptance.
pub fn advance(config: &Config, s: Scope<'_>, from: Phase, to: Phase) -> Result<(), Error> {
    if !scope_valid(s) || !to.follows(from) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    let r=c.query("UPDATE knative_cleanup_operations SET phase=$6,uncertain=false,updated_at=NOW() WHERE tenant_id=$1 AND workspace_id=$2 AND session_id=$3 AND operation_key=$4 AND phase=$5 AND NOT uncertain",&[Some(s.tenant),Some(s.workspace),Some(s.session),Some(s.key),Some(from.name()),Some(to.name())]).map_err(|_|Error::OutcomeUnknown)?;
    if r.command != "UPDATE 1" || r.transaction != Transaction::Idle {
        return Err(Error::Conflict);
    }
    Ok(())
}
/// Uncertain attempts retain the session fence; reconciliation must verify the
/// pinned resource absence before the executor can clear this marker.
pub fn mark_uncertain(config: &Config, s: Scope<'_>) -> Result<(), Error> {
    if !scope_valid(s) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    let r=c.query("UPDATE knative_cleanup_operations SET uncertain=true,updated_at=NOW() WHERE tenant_id=$1 AND workspace_id=$2 AND session_id=$3 AND operation_key=$4 AND phase<>'completed'",&[Some(s.tenant),Some(s.workspace),Some(s.session),Some(s.key)]).map_err(|_|Error::OutcomeUnknown)?;
    if r.command != "UPDATE 1" || r.transaction != Transaction::Idle {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Called only after the caller locks the authoritative workspace row. Blocks
/// new work throughout a workspace because legacy tasks may omit session IDs.
pub(super) fn check_new_work(
    c: &mut super::Session,
    tenant: &str,
    workspace: &str,
) -> Result<(), Error> {
    super::tenant_stop::admit(c, tenant)?;
    if one(c, "SELECT jsonb_build_object('blocked',true) FROM knative_cleanup_operations WHERE tenant_id=$1 AND workspace_id=$2 AND phase<>'completed' LIMIT 1", &[Some(tenant),Some(workspace)])?.is_some() {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Missing rows cannot be row-locked. Serialize orphan cleanup with recreation
/// using table locks; these are held only through the bounded resource stage.
pub(super) fn lock_scope(c: &mut super::Session, s: Scope<'_>, orphan: bool) -> Result<(), Error> {
    if orphan {
        for (sql, tag) in [
            ("SET LOCAL lock_timeout='5s'", "SET"),
            (
                "LOCK TABLE workspaces, sessions IN SHARE ROW EXCLUSIVE MODE",
                "LOCK TABLE",
            ),
        ] {
            let result = c.query(sql, &[]).map_err(|_| Error::Unavailable)?;
            if result.command != tag || result.transaction != Transaction::InTransaction {
                return Err(Error::Unavailable);
            }
        }
        if !orphan_eligible(c, s)? {
            return Err(Error::Conflict);
        }
    } else {
        one(c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR UPDATE",&[Some(s.workspace),Some(s.tenant)])?.ok_or(Error::Forbidden)?;
    }
    Ok(())
}
pub(super) fn orphan_eligible(c: &mut super::Session, s: Scope<'_>) -> Result<bool, Error> {
    Ok(one(c, "SELECT jsonb_build_object('eligible',true) WHERE NOT EXISTS(SELECT 1 FROM sessions WHERE id=$1) AND NOT EXISTS(SELECT 1 FROM workspaces WHERE id=$2 AND tenant_id IS DISTINCT FROM $3) AND NOT EXISTS(SELECT 1 FROM tasks WHERE workspace_id=$2 AND status IN ('pending','queued','assigned','running')) AND NOT EXISTS(SELECT 1 FROM interactive_session_operations WHERE workspace_id=$2 AND status<>'completed') AND NOT EXISTS(SELECT 1 FROM agent_trigger_operations WHERE workspace_id=$2 AND status<>'completed')", &[Some(s.session),Some(s.workspace),Some(s.tenant)])?.is_some())
}
