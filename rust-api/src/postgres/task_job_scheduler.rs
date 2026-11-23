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
            _ => return Err(Error::Invalid),
        };
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let records = rows(
            &mut c,
            &format!(
                "SELECT jsonb_build_object('id',t.id,'name',t.metadata->>'job_name','status',t.status) FROM tasks t WHERE t.tenant_id=$1 AND t.workspace_id=$2 AND t.metadata->>'source'='forgejo-webhook' AND t.metadata->>'repo'=$3 AND t.metadata->>'job_execution'='true' AND t.metadata->>'job_cleanup_scheduled' IS DISTINCT FROM 'true' AND t.id>$4 AND ({filter}) ORDER BY t.id LIMIT 40"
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
