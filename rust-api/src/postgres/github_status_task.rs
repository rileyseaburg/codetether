//! Build lifecycle publications from authoritative task/run state and immutable
//! GitHub admissions. A worker's replacement task metadata cannot change routing.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, rows, text},
    github_inbox::Binding,
    github_publish::Gateway,
    github_status_publish::{Message, Outcome},
    usage::Config,
};
use crate::{
    github::{
        check_plan::{self, Phase},
        commit_status::Publication,
    },
    http::Request,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub struct Prepared {
    pub operation: String,
    pub publication: Publication,
}
pub(super) struct Snapshot {
    pub suffix: String,
    pub plan: check_plan::Plan,
}
pub fn prepare(
    config: &Config,
    binding: &Binding<'_>,
    task_id: &str,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Prepared, Error> {
    let snapshot = prepare_plan(
        config,
        binding,
        task_id,
        &Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?,
        authorize,
    )?;
    Ok(Prepared {
        operation: format!("status:{}", snapshot.suffix),
        publication: Publication::from_plan(&snapshot.plan).map_err(|_| Error::Invalid)?,
    })
}
pub(super) struct AdmissionSnapshot {
    pub task: Object,
    pub run: Object,
    pub metadata: Object,
}

/// Resolve routing and run ownership independently of a commit publication.
/// Issue progress does not require a commit SHA or a check-run payload.
pub(super) fn admission_snapshot(
    config: &Config,
    binding: &Binding<'_>,
    task_id: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<AdmissionSnapshot, Error> {
    if task_id.is_empty() || task_id.len() > 100 || task_id.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let task=one(&mut c,"SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 FOR SHARE",&[Some(task_id),Some(binding.tenant),Some(binding.workspace)])?.ok_or(Error::Forbidden)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let admissions = rows(
        &mut c,
        include_str!("../../sql/github_status_admission.sql"),
        &[
            Some(binding.tenant),
            Some(&binding.installation.to_string()),
            Some(binding.repository),
            Some(binding.workspace),
            Some(task_id),
        ],
    )?;
    let [admission] = admissions.as_slice() else {
        return Err(Error::Conflict);
    };
    let Some(Value::Object(metadata)) = admission.get("metadata") else {
        return Err(Error::Conflict);
    };
    for (key, expected) in [
        ("source", "github-app"),
        ("repo", binding.repository),
        ("workspace_id", binding.workspace),
        ("target_agent_name", binding.worker),
        ("model_ref", binding.model),
    ] {
        if text(metadata, key)? != Some(expected) {
            return Err(Error::Conflict);
        }
    }
    if metadata.get("github_installation_id") != Some(&Value::from(binding.installation)) {
        return Err(Error::Conflict);
    }
    let run_id = text(admission, "run")?.ok_or(Error::Invalid)?;
    if run_id.is_empty() || run_id.len() > 100 || run_id.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let run = one(
        &mut c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE id=$1 AND task_id=$2 AND tenant_id=$3 FOR SHARE",
        &[Some(run_id), Some(task_id), Some(binding.tenant)],
    )?
    .ok_or(Error::Conflict)?;
    let snapshot = AdmissionSnapshot {
        task,
        run,
        metadata: metadata.clone(),
    };
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(snapshot)
}
pub(super) fn prepare_plan(
    config: &Config,
    binding: &Binding<'_>,
    task_id: &str,
    now: &Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    let AdmissionSnapshot {
        task,
        run,
        metadata,
    } = admission_snapshot(config, binding, task_id, authorize)?;
    let run_id = text(&run, "id")?.ok_or(Error::Invalid)?;
    let (phase, label) = match (text(&task, "status")?, text(&run, "status")?) {
        (Some("pending"), Some("queued")) => (Phase::Queued, "queued"),
        (Some("running"), Some("running")) => (Phase::InProgress, "in_progress"),
        (Some("completed"), Some("completed"))
        | (Some("failed"), Some("failed"))
        | (Some("cancelled"), Some("cancelled")) => (Phase::Completed, "completed"),
        _ => return Err(Error::Conflict),
    };
    let plan = check_plan::build(&task, &metadata, phase, now).map_err(|_| Error::Invalid)?;
    Ok(Snapshot {
        suffix: format!("{task_id}:{run_id}:{label}"),
        plan,
    })
}

impl<A: Authenticate> Runtime<A> {
    pub fn report_github_task_status(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        task_id: &str,
        credential: &Request,
    ) -> Result<Outcome, Error> {
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(|_| Error::Forbidden)?;
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?
            .filter(|s| !s.is_empty())
            .ok_or(Error::Forbidden)?;
        if text(&user, "tenant_id")? != Some(binding.tenant) {
            return Err(Error::Forbidden);
        }
        let load = || {
            prepare(&self.database, binding, task_id, |w| {
                self.authorize_github_workspace(binding, credential, subject, w)
            })
        };
        let prepared = load()?;
        let message = Message {
            operation: &prepared.operation,
            publication: prepared.publication,
        };
        self.publish_github_status_checked(binding, gateway, &message, credential, || {
            let current = load()?;
            if current.operation != message.operation || current.publication != message.publication
            {
                return Err(Error::Conflict);
            }
            Ok(())
        })
    }
}
