//! Authenticated review/fix handoffs with post-commit worker notification.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    forgejo_review_admission::{self, Options, Scope},
    forgejo_runtime::verified,
    forgejo_transcript::Binding,
};
use crate::{
    execution::Status,
    forgejo::{client::Client, publisher},
    http::Request,
    json::{Object, Value},
    policy::{Rule, input::build_input},
    timestamp::Timestamp,
};
use std::net::SocketAddr;
pub struct Target<'a> {
    pub address: SocketAddr,
    pub number: u64,
    pub options: Options<'a>,
}
pub struct Outcome {
    pub task_id: String,
    pub created: bool,
    pub notified: bool,
}
impl<A: Authenticate> Runtime<A> {
    pub fn start_forgejo_followup(
        &self,
        binding: &Binding<'_>,
        target: &Target<'_>,
        token: &str,
        credential: &Request,
    ) -> Result<Option<Outcome>, Error> {
        let user = verified(self, credential, binding.tenant).map_err(|_| Error::Forbidden)?;
        let user_id = text(&user, "user_id")?.ok_or(Error::Forbidden)?;
        let authorize = |parent: &Object, workspace: &Object| -> Result<(), Error> {
            if text(parent, "workspace_id")? != text(workspace, "id")? {
                return Err(Error::Forbidden);
            }
            let user = verified(self, credential, binding.tenant).map_err(|_| Error::Forbidden)?;
            if text(&user, "user_id")? != Some(user_id) {
                return Err(Error::Forbidden);
            }
            let Some(Value::Object(meta)) = parent.get("metadata") else {
                return Err(Error::Invalid);
            };
            let remote = match meta.get("forgejo_agent_task_id") {
                Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
                Some(Value::String(s)) => s.parse().ok(),
                _ => None,
            };
            if text(meta, "source")? != Some("forgejo-webhook")
                || text(meta, "repo")? != Some(binding.repository)
                || remote != Some(binding.remote_task)
            {
                return Err(Error::Forbidden);
            }
            let mut resource = parent.clone();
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
            let id = text(workspace, "id")?.ok_or(Error::Forbidden)?;
            let scope = self.authorize_rule_workspace(&identity, id)?;
            if !scope.may_write()
                || scope.tenant_id() != binding.tenant
                || Some(scope.path()) != text(workspace, "path")?
            {
                return Err(Error::Forbidden);
            }
            Ok(())
        };
        let (parent, workspace) = load(self, binding)?;
        authorize(&parent, &workspace)?;
        let Some(Value::Object(meta)) = parent.get("metadata") else {
            return Err(Error::Invalid);
        };
        if text(&parent, "status")? != Some("completed")
            || !matches!(
                text(meta, "workflow_stage")?,
                Some("code" | "fix" | "review")
            )
            || !matches!(
                meta.get("temporal_orchestrated"),
                None | Some(Value::Bool(false))
            )
            || meta.get("review_owner") == Some(&Value::Bool(true))
        {
            return Ok(None);
        }
        let fix = text(meta, "workflow_stage")? == Some("review");
        let client = Client::new(
            target.address,
            token,
            binding.repository,
            binding.remote_task,
        )
        .map_err(|_| Error::Invalid)?;
        let mut denied = None;
        let snapshot = client.pull_request(target.number, || {
            let result = load(self, binding).and_then(|(p, w)| authorize(&p, &w));
            result.map_err(|e| {
                denied = Some(e);
                publisher::Error::Unavailable
            })
        });
        if let Some(e) = denied {
            return Err(e);
        }
        let snapshot = snapshot.map_err(|_| Error::Unavailable)?;
        let authorize_followup = |task: &Object, workspace: &Object| {
            authorize(task, workspace)?;
            if fix
                && (task.get("result") != parent.get("result")
                    || task.get("error") != parent.get("error"))
            {
                return Err(Error::Conflict);
            }
            Ok(())
        };
        if fix {
            if !snapshot.open
                || text(meta, "pr_head_sha")?
                    .is_none_or(|head| !head.eq_ignore_ascii_case(&snapshot.head_sha))
            {
                return Ok(None);
            }
            let destination = super::forgejo_review_delivery::Destination {
                binding: Binding { ..*binding },
                address: target.address,
                issue: target.number,
            };
            super::forgejo_review_delivery::deliver(&self.database, &destination, token, |task| {
                let (_, workspace) = load(self, binding)?;
                authorize_followup(task, &workspace)
            })?;
        }
        if fix
            && crate::forgejo::review::verdict(text(&parent, "result")?.unwrap_or(""))
                != Some("CHANGES_REQUESTED")
        {
            return Ok(None);
        }
        let scope = Scope {
            tenant: binding.tenant,
            user: user_id,
            parent: binding.task,
            repository: binding.repository,
        };
        let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        let admit = if fix {
            forgejo_review_admission::admit_fix
        } else {
            forgejo_review_admission::admit
        };
        let admitted = admit(
            &self.database,
            &scope,
            &snapshot,
            &target.options,
            &now,
            authorize_followup,
        )?;
        let notified = if admitted.task.status() == Status::Pending {
            let (parent, workspace) = load(self, binding)?;
            authorize(&parent, &workspace)?;
            let published = self.execution_publisher.publish(&admitted.task).is_ok();
            let notified =
                super::dispatch_create::notify(self, binding.tenant, &admitted.task).is_ok();
            published && notified
        } else {
            true
        };
        Ok(Some(Outcome {
            task_id: admitted.task.id().into(),
            created: admitted.created,
            notified,
        }))
    }
}
fn load<A>(runtime: &Runtime<A>, binding: &Binding<'_>) -> Result<(Object, Object), Error> {
    let mut c = runtime.database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let parent = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
        &[Some(binding.task), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2",
        &[text(&parent, "workspace_id")?, Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok((parent, workspace))
}
