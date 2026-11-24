//! Authenticated recovery admission, followed by post-commit notification.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    forgejo_recovery_admission::{self as admission, Subject},
    forgejo_review_snapshot::Scope,
    forgejo_runtime::verified,
};
use crate::{
    execution::Status,
    forgejo::{client::Client, recovery_plan::Gate},
    http::Request,
    json::{Object, Value},
    policy::{Rule, input::build_input},
    timestamp::Timestamp,
};
use std::net::SocketAddr;
pub struct Target<'a> {
    pub address: SocketAddr,
    pub api_base: &'a str,
    pub model: &'a str,
}
pub enum Outcome {
    Skipped,
    Waiting,
    NeedsInput {
        blocker: String,
        domain: &'static str,
    },
    Dispatched(super::forgejo_owner_runtime::Dispatched),
}
fn number(o: &Object, key: &str) -> Result<u64, Error> {
    let value = match o.get(key) {
        Some(Value::Number(n)) => n.as_str(),
        Some(Value::String(s)) => s,
        _ => return Err(Error::Invalid),
    };
    value
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)
}
fn meta(row: &Object) -> Result<&Object, Error> {
    match row.get("metadata") {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(Error::Invalid),
    }
}
pub(super) fn paused(repo: &str, number: u64) -> bool {
    let key = format!("{repo}#{number}");
    std::env::var("FORGEJO_AUTOMATION_PAUSED_PRS")
        .unwrap_or_default()
        .split(',')
        .any(|s| s.trim().eq_ignore_ascii_case(&key))
}
impl<A: Authenticate> Runtime<A> {
    /// Target and token come from operator configuration. The native task and
    /// issue are read from the authorized managed source, never supplied by a caller.
    pub fn start_forgejo_recovery(
        &self,
        scope: &Scope<'_>,
        target: &Target<'_>,
        token: &str,
        credential: &Request,
    ) -> Result<Outcome, Error> {
        let initial_user =
            verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&initial_user, "user_id")?.ok_or(Error::Forbidden)?;
        let user = || {
            let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
            if text(&user, "user_id")? != Some(subject) {
                return Err(Error::Forbidden);
            }
            Ok(user)
        };
        let workspace_auth = |workspace: &Object| -> Result<(), Error> {
            user()?;
            if text(workspace, "tenant_id")? != Some(scope.tenant) {
                return Err(Error::Forbidden);
            }
            let id = text(workspace, "id")?.ok_or(Error::Forbidden)?;
            let identity = self
                .authentication
                .authenticate(credential)
                .map_err(|_| Error::Forbidden)?;
            let bound = self.authorize_rule_workspace(&identity, id)?;
            if !bound.may_write()
                || bound.tenant_id() != scope.tenant
                || Some(bound.path()) != text(workspace, "path")?
            {
                return Err(Error::Forbidden);
            }
            Ok(())
        };
        let read = |id: &str| -> Result<Object, Error> {
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let row = one(
                &mut c,
                "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
                &[Some(id), Some(scope.tenant)],
            )?
            .ok_or(Error::Forbidden)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            Ok(row)
        };
        let task_auth = |task: &Object| -> Result<(), Error> {
            if text(task, "tenant_id")? != Some(scope.tenant) {
                return Err(Error::Forbidden);
            }
            let mut resource = task.clone();
            resource.insert("type".into(), Value::String("task".into()));
            let input = build_input(&user()?, "tasks:write", &resource, &self.roles)
                .map_err(|_| Error::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => (),
                Ok(false) => return Err(Error::Forbidden),
                Err(_) => return Err(Error::Unavailable),
            }
            let id = text(task, "workspace_id")?
                .or(text(meta(task)?, "workspace_id")?)
                .ok_or(Error::Forbidden)?;
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let workspace = one(
                &mut c,
                "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2",
                &[Some(id), Some(scope.tenant)],
            )?
            .ok_or(Error::Forbidden)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            workspace_auth(&workspace)
        };
        if paused(scope.repository, scope.number) {
            return Err(Error::Forbidden);
        }
        let owner = read(scope.owner)?;
        task_auth(&owner)?;
        let m = meta(&owner)?;
        if text(m, "repo")? != Some(scope.repository)
            || number(m, "pr_number")? != scope.number
            || text(m, "pr_head_sha")? != Some(scope.head)
        {
            return Err(Error::Conflict);
        }
        let diagnose = |blocker: String, domain: &'static str| -> Result<Outcome, Error> {
            super::forgejo_recovery_diagnostic::record(
                &self.database,
                scope,
                &owner,
                &blocker,
                domain,
                |current| {
                    if paused(scope.repository, scope.number) {
                        return Err(Error::Forbidden);
                    }
                    task_auth(current)
                },
            )?;
            Ok(Outcome::NeedsInput { blocker, domain })
        };
        match crate::forgejo::recovery_plan::gate(&owner, true).map_err(|_| Error::Invalid)? {
            Gate::Skip => return Ok(Outcome::Skipped),
            Gate::NeedsInput { blocker, domain } => {
                return diagnose(blocker, domain);
            }
            Gate::Eligible => (),
        }
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let source = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND metadata->>'source'='forgejo-webhook' AND metadata->>'repo'=$2 AND metadata->'forgejo_published_pr'->>'number'=$3 AND metadata->>'forgejo_agent_task_id' IS NOT NULL ORDER BY created_at DESC,id DESC LIMIT 1",
            &[
                Some(scope.tenant),
                Some(scope.repository),
                Some(&scope.number.to_string()),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        let Some(source) = source else {
            return diagnose(
                "writer_authorization_missing".into(),
                "writer_authorization",
            );
        };
        task_auth(&source)?;
        let source_id = text(&source, "id")?.ok_or(Error::Invalid)?;
        let binding = meta(&source)?;
        let issue = number(binding, "issue_number")?;
        let native = number(binding, "forgejo_agent_task_id")?;
        let client = Client::new(target.address, token, scope.repository, native)
            .map_err(|_| Error::Invalid)?;
        let local = || -> Result<(), Error> {
            if paused(scope.repository, scope.number) || paused(scope.repository, issue) {
                return Err(Error::Forbidden);
            }
            let current = read(scope.owner)?;
            task_auth(&current)?;
            for key in ["status", "result", "error", "workspace_id"] {
                if current.get(key) != owner.get(key) {
                    return Err(Error::Conflict);
                }
            }
            let current_meta = meta(&current)?;
            for key in [
                "repo",
                "pr_number",
                "pr_head_sha",
                "branch_name",
                "review_attempt",
                "review_verdict",
                "review_error_reason",
            ] {
                if current_meta.get(key) != m.get(key) {
                    return Err(Error::Conflict);
                }
            }
            let current_source = read(source_id)?;
            task_auth(&current_source)?;
            if current_source.get("workspace_id") != source.get("workspace_id")
                || current_source.get("metadata") != source.get("metadata")
            {
                return Err(Error::Conflict);
            }
            Ok(())
        };
        let observe = || {
            let mut denied = None;
            let result = client.observe_recovery_writer(scope.number, scope.head, issue, || {
                local().map_err(|e| {
                    denied = Some(e);
                    crate::forgejo::publisher::Error::Unavailable
                })
            });
            if let Some(e) = denied {
                return Err(e);
            }
            let observed = result.map_err(|_| Error::Unavailable)?;
            if Some(observed.pull_request().branch.as_str()) != text(m, "branch_name")? {
                return Err(Error::Conflict);
            }
            Ok(observed)
        };
        let writer = observe()?;
        let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        let result = admission::admit(
            &self.database,
            scope,
            &admission::Options {
                user: subject,
                model: target.model,
                api_base: target.api_base,
            },
            &writer,
            &now,
            |s| match s {
                Subject::Control => observe().map(|_| ()),
                Subject::Task(task) => task_auth(task),
                Subject::Workspace(workspace) => workspace_auth(workspace),
            },
        )?;
        match result {
            admission::Outcome::Skipped => Ok(Outcome::Skipped),
            admission::Outcome::Waiting => Ok(Outcome::Waiting),
            admission::Outcome::NeedsInput { blocker, domain } => {
                Ok(Outcome::NeedsInput { blocker, domain })
            }
            admission::Outcome::Admitted(admitted) => {
                let notified = if admitted.task.status() == Status::Pending {
                    observe()?;
                    let task = read(admitted.task.id())?;
                    task_auth(&task)?;
                    if text(&task, "status")? == Some("pending") {
                        let published = self.execution_publisher.publish(&admitted.task).is_ok();
                        let notified =
                            super::dispatch_create::notify(self, scope.tenant, &admitted.task)
                                .is_ok();
                        published && notified
                    } else {
                        true
                    }
                } else {
                    true
                };
                Ok(Outcome::Dispatched(
                    super::forgejo_owner_runtime::Dispatched {
                        task_id: admitted.task.id().into(),
                        run_id: admitted.run_id,
                        created: admitted.created,
                        notified,
                    },
                ))
            }
        }
    }
}
