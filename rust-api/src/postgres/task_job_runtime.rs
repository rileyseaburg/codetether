//! Authenticated finite Job launch and read-only recovery of uncertain creation.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    forgejo_runtime::verified,
    task_job_launch::{Admission, Journal, Scope},
};
use crate::{
    forgejo::{client::Client as Forgejo, job_environment, publisher},
    http::Request,
    json::{Object, Value},
    policy::{Rule, input::build_input},
    task_jobs::{
        self,
        kubernetes::{Client, Error as RemoteError, Scope as Remote},
        manifest,
    },
};
use std::{collections::BTreeSet, net::SocketAddr};
pub struct Target<'a> {
    pub repository: &'a str,
    pub template: &'a str,
    pub forgejo: SocketAddr,
    pub limits: &'a task_jobs::Limits,
    pub allowed_nodes: &'a [String],
    pub excluded_nodes: &'a [String],
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Confirmed { created: bool, uid: String },
    Unresolved,
    Untracked,
    Busy,
    RetentionFull,
}
fn object<'a>(o: &'a Object, k: &str) -> Result<&'a Object, Error> {
    match o.get(k) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Invalid),
    }
}
fn number(o: &Object, k: &str) -> Result<Option<u64>, Error> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .map(Some)
            .ok_or(Error::Invalid),
        Some(Value::String(s)) => s
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .map(Some)
            .ok_or(Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
fn mapped<T>(result: Result<T, RemoteError>, denied: Option<Error>) -> Result<T, Error> {
    if result
        .as_ref()
        .is_err_and(|e| *e == RemoteError::OutcomeUnknown)
    {
        return Err(Error::OutcomeUnknown);
    }
    if let Some(e) = denied {
        return Err(e);
    }
    result.map_err(|e| match e {
        RemoteError::Invalid => Error::Invalid,
        RemoteError::Binding => Error::Conflict,
        RemoteError::Forbidden => Error::Forbidden,
        RemoteError::Unavailable => Error::Unavailable,
        RemoteError::OutcomeUnknown => Error::OutcomeUnknown,
    })
}
impl<A: Authenticate> Runtime<A> {
    pub fn launch_task_job(
        &self,
        scope: &Scope<'_>,
        target: &Target<'_>,
        kube_token: &str,
        forgejo_token: &str,
        credential: &Request,
    ) -> Result<Outcome, Error> {
        let initial = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&initial, "user_id")?.ok_or(Error::Forbidden)?;
        let authorize = |task: &Object| -> Result<(), Error> {
            let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
            if text(&user, "user_id")? != Some(subject)
                || text(task, "tenant_id")? != Some(scope.tenant)
                || text(task, "workspace_id")? != Some(scope.workspace)
            {
                return Err(Error::Forbidden);
            }
            let metadata = object(task, "metadata")?;
            if text(metadata, "source")? != Some("forgejo-webhook")
                || text(metadata, "repo")? != Some(target.repository)
            {
                return Err(Error::Conflict);
            }
            let mut resource = task.clone();
            resource.insert("type".into(), Value::String("task".into()));
            let input = build_input(&user, "tasks:write", &resource, &self.roles)
                .map_err(|_| Error::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => (),
                Ok(false) => return Err(Error::Forbidden),
                Err(_) => return Err(Error::Unavailable),
            }
            let identity = self
                .authentication
                .authenticate(credential)
                .map_err(|_| Error::Forbidden)?;
            let binding = self.authorize_rule_workspace(&identity, scope.workspace)?;
            if !binding.may_write() || binding.tenant_id() != scope.tenant {
                return Err(Error::Forbidden);
            }
            Ok(())
        };
        let read = || {
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let row = one(
                &mut c,
                "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
                &[Some(scope.task), Some(scope.tenant)],
            )?
            .ok_or(Error::Forbidden)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            Ok::<_, Error>(row)
        };
        let authority = || authorize(&read()?);
        let mut journal = Journal::open(&self.database, scope, authorize)?;
        let existing = journal.read(authorize)?;
        let client =
            Client::new(scope.gateway, kube_token, scope.namespace).map_err(|_| Error::Invalid)?;
        let remote = Remote {
            name: scope.name,
            task: scope.task,
            workspace: scope.workspace,
        };
        let mut denied = None;
        let observed = client.lookup(&remote, || match authority() {
            Ok(()) => true,
            Err(e) => {
                denied = Some(e);
                false
            }
        });
        let observed = mapped(observed, denied)?;
        if existing.is_some() {
            return if let Some(job) = observed {
                let created = journal.confirm(&job, authorize)?;
                Ok(Outcome::Confirmed {
                    created,
                    uid: text(object(&job, "metadata")?, "uid")?
                        .ok_or(Error::Invalid)?
                        .into(),
                })
            } else {
                Ok(Outcome::Unresolved)
            };
        }
        if observed.is_some() {
            return Ok(Outcome::Untracked);
        }
        let task = read()?;
        authorize(&task)?;
        let metadata = object(&task, "metadata")?;
        let check = || {
            let current = read()?;
            authorize(&current)?;
            if current.get("metadata") != task.get("metadata")
                || !matches!(
                    text(&current, "status")?,
                    Some("pending" | "queued" | "assigned" | "running" | "working" | "in_progress")
                )
            {
                return Err(Error::Conflict);
            }
            let paused = std::env::var("FORGEJO_AUTOMATION_PAUSED_PRS").unwrap_or_default();
            for field in ["pr_number", "issue_number"] {
                if let Some(n) = number(metadata, field)? {
                    let key = format!("{}#{n}", target.repository);
                    if paused
                        .split(',')
                        .any(|v| v.trim().eq_ignore_ascii_case(&key))
                    {
                        return Err(Error::Forbidden);
                    }
                }
            }
            Ok(())
        };
        check()?;
        let timeout = number(metadata, "job_timeout")?.ok_or(Error::Invalid)?;
        let routed = task_jobs::route(
            metadata,
            scope.workspace,
            timeout,
            &BTreeSet::from([target.repository.into()]),
        )
        .map_err(|_| Error::Invalid)?;
        for key in [
            "job_name",
            "job_readonly",
            "target_agent_name",
            "job_workspace_id",
            "required_capabilities",
        ] {
            if metadata.get(key) != routed.get(key) {
                return Err(Error::Conflict);
            }
        }
        let mut denied = None;
        let jobs = client.list(|| match check() {
            Ok(()) => true,
            Err(e) => {
                denied = Some(e);
                false
            }
        });
        let jobs = mapped(jobs, denied)?;
        let mut denied = None;
        let template = client.template(target.template, || match check() {
            Ok(()) => true,
            Err(e) => {
                denied = Some(e);
                false
            }
        });
        let template = mapped(template, denied)?;
        let needs_bootstrap = metadata.get("job_readonly") != Some(&Value::Bool(true))
            && text(metadata, "agent_type")? != Some("clone_repo");
        let environment = || {
            if !needs_bootstrap {
                return Ok(vec![]);
            }
            let forgejo = Forgejo::new(target.forgejo, forgejo_token, target.repository, 1)
                .map_err(|_| Error::Invalid)?;
            let request = job_environment::Request {
                workspace: scope.workspace,
                branch: text(metadata, "branch_name")?,
                head: text(metadata, "pr_head_sha")?,
                pr: number(metadata, "pr_number")?,
            };
            let mut denied = None;
            let env = forgejo.job_environment(&request, || {
                check().map_err(|e| {
                    denied = Some(e);
                    publisher::Error::Unavailable
                })
            });
            if let Some(e) = denied {
                return Err(e);
            }
            env.map_err(|_| Error::Unavailable)
        };
        let env = environment()?;
        let manifest = manifest::build(
            &task,
            &template,
            &manifest::Options {
                allowed_nodes: target.allowed_nodes,
                excluded_nodes: target.excluded_nodes,
                bootstrap: &env,
            },
        )
        .map_err(|_| Error::Invalid)?;
        match journal.admit(&manifest, &jobs, target.limits, |task| {
            authorize(task)?;
            check()
        })? {
            Admission::Existing => return Ok(Outcome::Unresolved),
            Admission::Busy => return Ok(Outcome::Busy),
            Admission::RetentionFull => return Ok(Outcome::RetentionFull),
            Admission::New => (),
        }
        let mut first = true;
        let mut denied = None;
        let result = client.create(&remote, &manifest, || {
            let result = if first {
                first = false;
                (|| {
                    check()?;
                    if environment()? != env {
                        return Err(Error::Conflict);
                    }
                    check()
                })()
            } else {
                authority()
            };
            match result {
                Ok(()) => true,
                Err(e) => {
                    denied = Some(e);
                    false
                }
            }
        });
        let job = mapped(result, denied)?;
        let created = journal.confirm(&job, authorize)?;
        Ok(Outcome::Confirmed {
            created,
            uid: text(object(&job, "metadata")?, "uid")?
                .ok_or(Error::Invalid)?
                .into(),
        })
    }
}
