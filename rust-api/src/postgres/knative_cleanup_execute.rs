//! Executes one bounded cleanup stage, retaining workspace locks during I/O.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    knative_cleanup::{self as journal, Phase, Scope},
    usage::Config,
};
use crate::{
    http::client::LocalClient,
    knative_worker::{
        self,
        delete::{self, Resource, State},
    },
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Progress,
    Completed,
}
pub(super) fn eligible(
    c: &mut Session,
    s: Scope<'_>,
    cutoff: &Timestamp,
    orphan: bool,
) -> Result<bool, Error> {
    if orphan {
        return journal::orphan_eligible(c, s);
    }
    Ok(one(c,"SELECT jsonb_build_object('eligible',true) FROM sessions WHERE id=$1 AND workspace_id=$2 AND (tenant_id=$3 OR tenant_id IS NULL) AND ((worker_status='terminated' AND knative_service_name IS NOT NULL) OR COALESCE(last_activity_at,updated_at,created_at)<$4::timestamptz) AND NOT EXISTS(SELECT 1 FROM tasks WHERE workspace_id=$2 AND tenant_id=$3 AND status IN ('pending','queued','assigned','running')) AND NOT EXISTS(SELECT 1 FROM interactive_session_operations WHERE workspace_id=$2 AND tenant_id=$3 AND status<>'completed') AND NOT EXISTS(SELECT 1 FROM agent_trigger_operations WHERE workspace_id=$2 AND tenant_id=$3 AND status<>'completed')",&[Some(s.session),Some(s.workspace),Some(s.tenant),Some(&cutoff.isoformat())])?.is_some())
}
/// Config/gateway and cutoff come from trusted operator configuration. This is
/// not exposed as a public endpoint. Database admission and execution locks
/// coordinate cleanup with native task creation and interactive sessions.
pub fn execute(
    config: &Config,
    client: &LocalClient,
    s: Scope<'_>,
    cutoff: &Timestamp,
    mut authorize: impl FnMut() -> bool,
) -> Result<Outcome, Error> {
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row=one(&mut c,"SELECT to_jsonb(o) FROM knative_cleanup_operations o WHERE tenant_id=$1 AND workspace_id=$2 AND session_id=$3 AND operation_key=$4",&[Some(s.tenant),Some(s.workspace),Some(s.session),Some(s.key)])?.ok_or(Error::Conflict)?;
    let orphan = row.get("orphan") == Some(&crate::json::Value::Bool(true));
    journal::lock_scope(&mut c, s, orphan)?;
    // Re-read after locking: another executor may have advanced the journal.
    let row=one(&mut c,"SELECT to_jsonb(o) FROM knative_cleanup_operations o WHERE tenant_id=$1 AND workspace_id=$2 AND session_id=$3 AND operation_key=$4",&[Some(s.tenant),Some(s.workspace),Some(s.session),Some(s.key)])?.ok_or(Error::Conflict)?;
    if text(&row, "kube_address")? != Some(client.address().to_string().as_str()) {
        return Err(Error::Conflict);
    }
    let phase = text(&row, "phase")?.ok_or(Error::Invalid)?;
    if phase == "completed" {
        return Ok(Outcome::Completed);
    }
    if !orphan {
        one(&mut c,"SELECT jsonb_build_object('id',id) FROM sessions WHERE id=$1 AND workspace_id=$2 AND (tenant_id=$3 OR tenant_id IS NULL) FOR SHARE",&[Some(s.session),Some(s.workspace),Some(s.tenant)])?.ok_or(Error::Forbidden)?;
    }
    if !eligible(&mut c, s, cutoff, orphan)? {
        return Err(Error::Conflict);
    }
    let (resource, uid, from, to, fresh) = match phase {
        "admitted" => (
            Resource::Trigger,
            "trigger_uid",
            "trigger_deleting",
            "trigger_absent",
            true,
        ),
        "trigger_deleting" => (
            Resource::Trigger,
            "trigger_uid",
            "trigger_deleting",
            "trigger_absent",
            false,
        ),
        "trigger_absent" => (
            Resource::Service,
            "service_uid",
            "service_deleting",
            "completed",
            true,
        ),
        "service_deleting" => (
            Resource::Service,
            "service_uid",
            "service_deleting",
            "completed",
            false,
        ),
        _ => return Err(Error::Invalid),
    };
    let scope = knative_worker::Scope {
        namespace: text(&row, "namespace")?.ok_or(Error::Invalid)?,
        session: s.session,
        tenant: s.tenant,
        workspace: s.workspace,
    };
    let uid = text(&row, uid)?;
    let service_absent = text(&row, "service_uid")?.is_none();
    let trigger_absent = text(&row, "trigger_uid")?.is_none();
    if fresh {
        let (a, b) = if phase == "admitted" {
            (Phase::Admitted, Phase::TriggerDeleting)
        } else {
            (Phase::TriggerAbsent, Phase::ServiceDeleting)
        };
        journal::advance(config, s, a, b)?;
    }
    let mut check = || authorize() && eligible(&mut c, s, cutoff, orphan).unwrap_or(false);
    let result = (|| {
        if matches!(resource, Resource::Trigger)
            && service_absent
            && delete::discover(client, &scope, Resource::Service, &mut check)?.is_some()
        {
            return Err(delete::Error::Conflict);
        }
        if matches!(resource, Resource::Service)
            && trigger_absent
            && delete::discover(client, &scope, Resource::Trigger, &mut check)?.is_some()
        {
            return Err(delete::Error::Conflict);
        }
        match uid {
            Some(uid) if fresh => delete::remove(client, &scope, resource, uid, &mut check),
            Some(uid) => delete::inspect(client, &scope, resource, uid, &mut check),
            None => match delete::discover(client, &scope, resource, &mut check)? {
                None => Ok(State::Absent),
                Some(_) => Err(delete::Error::Conflict),
            },
        }
    })();
    match result {
        Ok(State::Pending) => Ok(Outcome::Pending),
        Err(_) => {
            journal::mark_uncertain(config, s)?;
            Err(Error::OutcomeUnknown)
        }
        Ok(State::Absent) => {
            if !authorize() || !eligible(&mut c, s, cutoff, orphan)? {
                journal::mark_uncertain(config, s)?;
                return Err(Error::OutcomeUnknown);
            }
            // Only a verified absence can resolve uncertainty. This update and final
            // session cleanup commit together; the pre-I/O marker was committed earlier.
            let r=c.query("UPDATE knative_cleanup_operations SET phase=$6,uncertain=false,updated_at=NOW() WHERE tenant_id=$1 AND workspace_id=$2 AND session_id=$3 AND operation_key=$4 AND phase=$5",&[Some(s.tenant),Some(s.workspace),Some(s.session),Some(s.key),Some(from),Some(to)]).map_err(|_|Error::OutcomeUnknown)?;
            if r.command != "UPDATE 1" {
                return Err(Error::Conflict);
            }
            if to == "completed" && !orphan {
                let r=c.query("UPDATE sessions SET worker_status='terminated',knative_service_name=NULL WHERE id=$1 AND workspace_id=$2 AND (tenant_id=$3 OR tenant_id IS NULL)",&[Some(s.session),Some(s.workspace),Some(s.tenant)]).map_err(|_|Error::OutcomeUnknown)?;
                if r.command != "UPDATE 1" {
                    return Err(Error::Conflict);
                }
            }
            command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
            Ok(if to == "completed" {
                Outcome::Completed
            } else {
                Outcome::Progress
            })
        }
    }
}
