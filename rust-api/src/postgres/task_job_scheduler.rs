//! Scoped scheduler discovery; cursors advance past failed tasks independently.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, rows, text},
    forgejo_runtime::verified,
    task_job_launch::Scope,
    task_job_runtime::Target,
};
use crate::{
    http::Request,
    json::{Object, Value},
    task_jobs::config::Config,
};
use std::net::SocketAddr;
impl<A: Authenticate> Runtime<A> {
    fn job_scope_authority(
        &self,
        job: &Config,
        credential: &Request,
        subject: &Value,
    ) -> Result<(), Error> {
        let user = verified(self, credential, &job.tenant).map_err(|_| Error::Forbidden)?;
        if user.get("user_id") != Some(subject) {
            return Err(Error::Forbidden);
        }
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(|_| Error::Forbidden)?;
        let bound = self.authorize_rule_workspace(&identity, &job.workspace)?;
        if !bound.may_write() || bound.tenant_id() != job.tenant {
            return Err(Error::Forbidden);
        }
        Ok(())
    }
    pub(crate) fn task_job_sources(
        &self,
        job: &Config,
        lane: usize,
        after: &str,
        credential: &Request,
    ) -> Result<Vec<Object>, Error> {
        let user = verified(self, credential, &job.tenant).map_err(|_| Error::Forbidden)?;
        let subject = user.get("user_id").ok_or(Error::Forbidden)?;
        self.job_scope_authority(job, credential, subject)?;
        let filter = match lane {
            0 => "t.status IN ('completed','failed','cancelled')",
            1 => {
                "t.status NOT IN ('completed','failed','cancelled') AND t.metadata->>'job_readonly'='true'"
            }
            2 => {
                "t.status NOT IN ('completed','failed','cancelled') AND t.metadata->>'job_readonly' IS DISTINCT FROM 'true'"
            }
            3 => {
                "t.status='failed' AND t.metadata->>'job_controller_failed'='true' AND t.metadata->>'job_failure_notified' IS DISTINCT FROM 'true'"
            }
            _ => return Err(Error::Invalid),
        };
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let records = rows(
            &mut c,
            &format!(
                "SELECT jsonb_build_object('id',t.id,'name',t.metadata->>'job_name','status',t.status) FROM tasks t WHERE t.tenant_id=$1 AND t.workspace_id=$2 AND t.metadata->>'source'='forgejo-webhook' AND t.metadata->>'repo'=$3 AND t.metadata->>'job_execution'='true' AND ({lane}=3 OR t.metadata->>'job_cleanup_scheduled' IS DISTINCT FROM 'true') AND t.id>$4 AND ({filter}) ORDER BY t.id LIMIT 40"
            ),
            &[
                Some(&job.tenant),
                Some(&job.workspace),
                Some(&job.repository),
                Some(after),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        self.job_scope_authority(job, credential, subject)?;
        Ok(records)
    }
    pub(crate) fn tick_task_job(
        &self,
        job: &Config,
        source: &Object,
        forgejo: SocketAddr,
        tokens: (&str, &str),
        credential: &Request,
    ) -> Result<(), Error> {
        let scope = Scope {
            tenant: &job.tenant,
            task: text(source, "id")?.ok_or(Error::Invalid)?,
            workspace: &job.workspace,
            gateway: job.address,
            namespace: &job.namespace,
            name: text(source, "name")?.ok_or(Error::Invalid)?,
        };
        let target = Target {
            repository: &job.repository,
            template: &job.template,
            forgejo,
            limits: &job.limits,
            allowed_nodes: &job.allowed,
            excluded_nodes: &job.excluded,
        };
        if matches!(
            text(source, "status")?,
            Some("pending" | "queued" | "assigned" | "running" | "working" | "in_progress")
        ) {
            self.launch_task_job(&scope, &target, tokens.0, tokens.1, credential)?;
        }
        self.reconcile_task_job(&scope, &target, job.ttl, tokens.0, tokens.1, credential)?;
        Ok(())
    }
}

impl<A: Authenticate> Runtime<A> {
    pub(crate) fn notify_task_job_failure(
        &self,
        job: &Config,
        source: &Object,
        forgejo: SocketAddr,
        token: &str,
        credential: &Request,
    ) -> Result<(), Error> {
        use super::{execution_claim::one, forgejo_transcript::Binding};
        use crate::forgejo::{client::Client, publisher};
        let id = text(source, "id")?.ok_or(Error::Invalid)?;
        let initial = verified(self, credential, &job.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&initial, "user_id")?.ok_or(Error::Forbidden)?;
        let name = text(source, "name")?.ok_or(Error::Invalid)?;
        let scope = Scope {
            tenant: &job.tenant,
            task: id,
            workspace: &job.workspace,
            gateway: job.address,
            namespace: &job.namespace,
            name,
        };
        let target = Target {
            repository: &job.repository,
            template: &job.template,
            forgejo,
            limits: &job.limits,
            allowed_nodes: &job.allowed,
            excluded_nodes: &job.excluded,
        };
        let read = || {
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let task = one(
                &mut c,
                "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
                &[Some(id), Some(&job.tenant)],
            )?
            .ok_or(Error::Forbidden)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            self.authorize_job(&scope, &target, credential, subject, &task)?;
            Ok::<_, Error>(task)
        };
        let task = read()?;
        let Some(Value::Object(meta)) = task.get("metadata") else {
            return Err(Error::Invalid);
        };
        if text(&task, "status")? != Some("failed")
            || meta.get("job_controller_failed") != Some(&Value::Bool(true))
        {
            return Err(Error::Conflict);
        }
        if meta.get("job_failure_notified") == Some(&Value::Bool(true)) {
            return Ok(());
        }
        let temporal = match meta.get("temporal_orchestrated") {
            None | Some(Value::Bool(false)) => false,
            Some(Value::Bool(true)) => true,
            _ => return Err(Error::Invalid),
        };
        let stage = text(meta, "workflow_stage")?;
        // Preserve the legacy notification boundary: only these standalone
        // stages own a native lifecycle update. Other stages are observed by
        // their workflow/owner through the persisted task outcome.
        let child = if temporal {
            !matches!(
                stage,
                Some("prepare" | "code" | "fix" | "review" | "remediate")
            )
        } else {
            !matches!(stage, Some("code" | "fix" | "review"))
        };
        let positive = |key| -> Result<u64, Error> {
            let value = match meta.get(key) {
                Some(Value::Number(n)) => n.as_str(),
                Some(Value::String(s)) => s,
                _ => return Err(Error::Invalid),
            };
            value
                .parse::<u64>()
                .ok()
                .filter(|v| *v > 0 && *v <= i64::MAX as u64)
                .ok_or(Error::Invalid)
        };
        let native = if child {
            0
        } else {
            positive("forgejo_agent_task_id")?
        };
        let check = |current: &Object| {
            self.authorize_job(&scope, &target, credential, subject, current)?;
            if current.get("status") != task.get("status")
                || current.get("metadata") != task.get("metadata")
            {
                return Err(Error::Conflict);
            }
            Ok(())
        };
        let binding = Binding {
            tenant: &job.tenant,
            task: id,
            repository: &job.repository,
            remote_task: native,
        };
        if temporal && !child {
            let settings = job
                .temporal
                .iter()
                .find(|t| t.remote_task == native)
                .ok_or(Error::Invalid)?;
            let secret = crate::forgejo::config::read(&settings.token, 4096)
                .map_err(|_| Error::Unavailable)?;
            if text(&task, "session_id")?
                .filter(|s| !s.is_empty())
                .or(text(meta, "session_id")?)
                .is_some_and(|s| !s.is_empty())
            {
                self.publish_forgejo_task(&binding, forgejo, token, credential, false)
                    .map_err(|_| Error::Unavailable)?;
            }
            let destination = super::temporal_signals::Destination {
                tenant: &job.tenant,
                repository: &job.repository,
                remote_task: native,
                address: settings.address,
                namespace: &settings.namespace,
                run_id: &settings.run_id,
            };
            if !super::temporal_signals::publish(
                &self.database,
                &destination,
                id,
                secret.trim(),
                check,
            )? {
                return Err(Error::Conflict);
            }
        } else if !child {
            let issue = positive("issue_number").or_else(|_| positive("pr_number"))?;
            if text(&task, "session_id")?
                .filter(|s| !s.is_empty())
                .or(text(meta, "session_id")?)
                .is_some_and(|s| !s.is_empty())
            {
                self.publish_forgejo_task(&binding, forgejo, token, credential, true)
                    .map_err(|_| Error::Unavailable)?;
            } else {
                let error = text(&task, "error")?
                    .filter(|s| !s.is_empty())
                    .unwrap_or("kubernetes_job_terminated");
                let client = Client::new(forgejo, token, &job.repository, native)
                    .map_err(|_| Error::Invalid)?;
                client
                    .fail_without_session(id, error, || {
                        check(&read().map_err(|_| publisher::Error::Unavailable)?)
                            .map_err(|_| publisher::Error::Unavailable)
                    })
                    .map_err(|_| Error::Unavailable)?;
            }
            let destination = super::forgejo_terminal::Destination {
                binding,
                address: forgejo,
                issue,
            };
            super::forgejo_terminal::publish(&self.database, &destination, token, check)?
                .ok_or(Error::Conflict)?;
        }
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let current = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            &[Some(id), Some(&job.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        check(&current)?;
        let updated=one(&mut c,"WITH updated AS (UPDATE tasks SET metadata=metadata || jsonb_build_object('job_failure_notified',true),updated_at=NOW() WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(updated) FROM updated",&[Some(id),Some(&job.tenant)])?.ok_or(Error::Conflict)?;
        self.authorize_job(&scope, &target, credential, subject, &updated)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(())
    }
}
