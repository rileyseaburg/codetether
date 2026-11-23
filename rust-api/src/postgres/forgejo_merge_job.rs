//! Bounded, tenant/workspace-scoped merge discovery. Each source is independent.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, rows, text},
    forgejo_merge_context::Scope,
    forgejo_merge_runtime::{Outcome, Target},
    forgejo_runtime::verified,
};
use crate::{
    forgejo::{client::Client, config::AutoMerge, publisher},
    http::Request,
    json::{Object, Value},
    policy::{Rule, input::build_input},
};
use std::net::SocketAddr;
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(Error::Invalid),
    }
}
fn positive(row: &Object, key: &str) -> Result<u64, Error> {
    let value = match row.get(key) {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Number(n)) => n.as_str(),
        _ => return Err(Error::Invalid),
    };
    value
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)
}
impl<A: Authenticate> Runtime<A> {
    fn merge_job_authority(
        &self,
        job: &AutoMerge,
        credential: &Request,
        subject: &Value,
    ) -> Result<Object, Error> {
        let user = verified(self, credential, &job.tenant).map_err(|_| Error::Forbidden)?;
        if user.get("user_id") != Some(subject) {
            return Err(Error::Forbidden);
        }
        for id in std::iter::once(job.workspace.as_str()).chain(job.review_workspace.as_deref()) {
            let identity = self
                .authentication
                .authenticate(credential)
                .map_err(|_| Error::Forbidden)?;
            let bound = self.authorize_rule_workspace(&identity, id)?;
            if !bound.may_write() || bound.tenant_id() != job.tenant {
                return Err(Error::Forbidden);
            }
        }
        Ok(user)
    }
    pub(crate) fn forgejo_merge_sources(
        &self,
        job: &AutoMerge,
        after: &str,
        credential: &Request,
    ) -> Result<Vec<String>, Error> {
        let user = verified(self, credential, &job.tenant).map_err(|_| Error::Forbidden)?;
        let subject = user.get("user_id").ok_or(Error::Forbidden)?;
        self.merge_job_authority(job, credential, subject)?;
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let records = rows(
            &mut c,
            "SELECT jsonb_build_object('id',t.id) FROM tasks t LEFT JOIN forgejo_merge_intents m ON m.tenant_id=t.tenant_id AND m.repository=$3 AND m.pr_number::text=t.metadata->'forgejo_published_pr'->>'number' WHERE t.tenant_id=$1 AND t.workspace_id=$2 AND t.metadata->>'source'='forgejo-webhook' AND t.metadata->>'repo'=$3 AND t.metadata ? 'forgejo_published_pr' AND t.id>$4 AND (t.metadata->'forgejo_published_pr'->>'automerge_terminal' IS DISTINCT FROM 'true' OR m.state='posting') ORDER BY t.id LIMIT 50",
            &[
                Some(&job.tenant),
                Some(&job.workspace),
                Some(&job.repository),
                Some(after),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        self.merge_job_authority(job, credential, subject)?;
        records
            .iter()
            .map(|r| text(r, "id")?.map(str::to_owned).ok_or(Error::Invalid))
            .collect()
    }
    pub(crate) fn tick_forgejo_merge(
        &self,
        job: &AutoMerge,
        id: &str,
        address: SocketAddr,
        token: &str,
        credential: &Request,
    ) -> Result<Outcome, Error> {
        let user = verified(self, credential, &job.tenant).map_err(|_| Error::Forbidden)?;
        let subject = user.get("user_id").ok_or(Error::Forbidden)?;
        let read = || {
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let row=one(&mut c,"SELECT jsonb_build_object('source',to_jsonb(t),'intent',to_jsonb(m)) FROM tasks t LEFT JOIN forgejo_merge_intents m ON m.tenant_id=t.tenant_id AND m.repository=$3 AND m.pr_number::text=t.metadata->'forgejo_published_pr'->>'number' WHERE t.id=$4 AND t.tenant_id=$1 AND t.workspace_id=$2 AND t.metadata->>'source'='forgejo-webhook' AND t.metadata->>'repo'=$3",
                &[Some(&job.tenant),Some(&job.workspace),Some(&job.repository),Some(id)])?.ok_or(Error::Forbidden)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            Ok::<_, Error>(row)
        };
        self.merge_job_authority(job, credential, subject)?;
        let selected = read()?;
        let source = object(&selected, "source")?;
        let check = || {
            let user = self.merge_job_authority(job, credential, subject)?;
            let current = read()?;
            let current = object(&current, "source")?;
            for key in ["metadata", "workspace_id", "status"] {
                if current.get(key) != source.get(key) {
                    return Err(Error::Conflict);
                }
            }
            let mut resource = current.clone();
            resource.insert("type".into(), Value::String("task".into()));
            let input = build_input(&user, "tasks:write", &resource, &self.roles)
                .map_err(|_| Error::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => Ok(()),
                Ok(false) => Err(Error::Forbidden),
                Err(_) => Err(Error::Unavailable),
            }
        };
        check()?;
        let metadata = object(source, "metadata")?;
        let number = positive(object(metadata, "forgejo_published_pr")?, "number")?;
        let issue = positive(metadata, "issue_number")?;
        let native = positive(metadata, "forgejo_agent_task_id")?;
        let head = if let Some(Value::Object(intent)) = selected.get("intent") {
            text(object(intent, "binding")?, "head")?
                .ok_or(Error::Invalid)?
                .to_owned()
        } else {
            if text(source, "status")? == Some("cancelled") {
                return Ok(Outcome::Ineligible("source-cancelled"));
            }
            let client =
                Client::new(address, token, &job.repository, native).map_err(|_| Error::Invalid)?;
            let mut denied = None;
            let result = client.pull_request(number, || {
                check().map_err(|e| {
                    denied = Some(e);
                    publisher::Error::Unavailable
                })
            });
            if let Some(e) = denied {
                return Err(e);
            }
            let pr = result.map_err(|_| Error::Unavailable)?;
            pr.head_sha
        };
        check()?;
        self.merge_forgejo(
            &Scope {
                tenant: &job.tenant,
                repository: &job.repository,
                number,
                issue,
                native_task: native,
                head: &head,
                review_workspace: job.review_workspace.as_deref(),
                gateway: &address.to_string(),
            },
            &Target {
                address,
                api_base: &job.api_base,
                required: &job.required,
                source_task: Some((id, &job.workspace)),
            },
            token,
            credential,
        )
    }
}
