//! Follow journaled clone/review/fix chains; never trust a task-supplied redirect.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, rows, text},
    forgejo_runtime::verified,
    forgejo_transcript::Binding,
};
use crate::{
    forgejo::{client::Client, lifecycle::State},
    http::Request,
    json::{Object, Value},
    policy::{Rule, input::build_input},
};
use std::net::SocketAddr;
impl<A: Authenticate> Runtime<A> {
    pub fn active_forgejo_task(
        &self,
        seed: &Binding<'_>,
        address: SocketAddr,
        token: &str,
        credential: &Request,
    ) -> Result<Option<String>, Error> {
        let user = verified(self, credential, seed.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?;
        let mut current = seed.task.to_owned();
        let mut visited = std::collections::HashSet::new();
        for _ in 0..128 {
            if !visited.insert(current.clone()) {
                return Err(Error::Conflict);
            }
            let user = verified(self, credential, seed.tenant).map_err(|_| Error::Forbidden)?;
            if text(&user, "user_id")? != Some(subject) {
                return Err(Error::Forbidden);
            }
            let binding = Binding {
                task: &current,
                ..*seed
            };
            match self.forgejo_handoff_step(&binding, address, token, credential)? {
                Some(next) if next == current => return Ok(Some(current)),
                Some(next) => current = next,
                None => return Ok(None),
            }
        }
        Err(Error::Conflict)
    }

    fn forgejo_handoff_step(
        &self,
        seed: &Binding<'_>,
        address: SocketAddr,
        token: &str,
        credential: &Request,
    ) -> Result<Option<String>, Error> {
        let user = verified(self, credential, seed.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?;
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let found = rows(
            &mut c,
            "SELECT record FROM (SELECT to_jsonb(j) AS record,created_at,task_id FROM forgejo_review_admissions j WHERE tenant_id=$1 AND parent_task_id=$2 UNION ALL SELECT to_jsonb(j) || jsonb_build_object('_post_clone',true),created_at,task_id FROM post_clone_admissions j WHERE tenant_id=$1 AND parent_task_id=$2) links ORDER BY created_at,task_id LIMIT 2",
            &[Some(seed.tenant), Some(seed.task)],
        )?;
        if found.is_empty() {
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            return Ok(Some(seed.task.into()));
        }
        if found.len() != 1 {
            return Err(Error::Conflict);
        }
        let receipt = &found[0];
        let post_clone = receipt.get("_post_clone") == Some(&Value::Bool(true));
        let child = text(receipt, "task_id")?.ok_or(Error::Unavailable)?;
        if child == seed.task {
            return Err(Error::Conflict);
        }
        let parent = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
            &[Some(seed.task), Some(seed.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        let task = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
            &[Some(child), Some(seed.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        if post_clone {
            validate_clone(&mut c, receipt, &parent, &task)?;
        }
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        let authorize = |task: &Object| -> Result<(), Error> {
            let user = verified(self, credential, seed.tenant).map_err(|_| Error::Forbidden)?;
            if text(&user, "user_id")? != Some(subject) {
                return Err(Error::Forbidden);
            }
            let Some(Value::Object(m)) = task.get("metadata") else {
                return Err(Error::Invalid);
            };
            if !matches!(
                m.get("temporal_orchestrated"),
                None | Some(Value::Bool(false))
            ) || m.get("review_owner") == Some(&Value::Bool(true))
            {
                return Err(Error::Conflict);
            }
            let remote = match m.get("forgejo_agent_task_id") {
                Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
                Some(Value::String(s)) => s.parse().ok(),
                _ => None,
            };
            if text(m, "repo")? != Some(seed.repository)
                || text(m, "source")? != Some("forgejo-webhook")
                || remote != Some(seed.remote_task)
            {
                return Err(Error::Forbidden);
            }
            let mut resource = task.clone();
            resource.insert("type".into(), Value::String("task".into()));
            for action in ["tasks:read", "tasks:write"] {
                let input = build_input(&user, action, &resource, &self.roles)
                    .map_err(|_| Error::Forbidden)?;
                match self.opa.evaluate(Rule::Access, &input) {
                    Ok(true) => (),
                    Ok(false) => return Err(Error::Forbidden),
                    Err(_) => return Err(Error::Unavailable),
                }
            }
            let identity = self
                .authentication
                .authenticate(credential)
                .map_err(|_| Error::Forbidden)?;
            let scope = self.authorize_rule_workspace(
                &identity,
                text(task, "workspace_id")?.ok_or(Error::Forbidden)?,
            )?;
            if !scope.may_write() || scope.tenant_id() != seed.tenant {
                return Err(Error::Forbidden);
            }
            Ok(())
        };
        authorize(&parent)?;
        authorize(&task)?;
        let Some(Value::Object(meta)) = task.get("metadata") else {
            return Err(Error::Invalid);
        };
        if (!post_clone
            && (text(meta, "parent_task_id")? != Some(seed.task)
                || !valid_transition(&parent, meta)?))
            || text(&parent, "workspace_id")? != text(&task, "workspace_id")?
        {
            return Err(Error::Conflict);
        }
        if text(&task, "status")? == Some("pending") {
            let now =
                crate::timestamp::Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
            let pending = crate::execution::AgentTask::from_row(&task, &now)
                .map_err(|_| Error::Unavailable)?;
            let published = self.execution_publisher.publish(&pending).is_ok();
            let notified = super::dispatch_create::notify(self, seed.tenant, &pending).is_ok();
            if !published || !notified {
                eprintln!("Forgejo task remains queued; notification deferred");
            }
        }
        if let Some(gateway) = text(receipt, "handoff_gateway")? {
            if gateway != address.to_string() {
                return Err(Error::Conflict);
            }
            return Ok(ready(&task, child));
        }
        let state = match text(&task, "status")? {
            Some("pending" | "queued" | "assigned" | "running") => State::Running,
            Some("completed") => State::Completed,
            Some("failed") => State::Failed,
            Some("cancelled") => State::Cancelled,
            _ => return Err(Error::Conflict),
        };
        let client = Client::new(address, token, seed.repository, seed.remote_task)
            .map_err(|_| Error::Invalid)?;
        if post_clone {
            client.handoff_execution(child, state)
        } else {
            client.handoff_task(
                child,
                text(meta, "pr_head_sha")?.ok_or(Error::Invalid)?,
                text(meta, "branch_name")?.ok_or(Error::Invalid)?,
                state,
            )
        }
        .map_err(|_| Error::OutcomeUnknown)?;
        // Save only a confirmed receipt. A lost response retries the same PATCH.
        authorize(&task)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let locked_parent = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(seed.task), Some(seed.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        let locked = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(child), Some(seed.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        authorize(&locked_parent)?;
        authorize(&locked)?;
        if text(&locked, "workspace_id")? != text(&locked_parent, "workspace_id")? {
            return Err(Error::Conflict);
        }
        let Some(Value::Object(locked_meta)) = locked.get("metadata") else {
            return Err(Error::Invalid);
        };
        if !post_clone
            && (text(locked_meta, "parent_task_id")? != Some(seed.task)
                || !valid_transition(&locked_parent, locked_meta)?)
        {
            return Err(Error::Conflict);
        }
        if post_clone {
            validate_clone(&mut c, receipt, &locked_parent, &locked)?;
        }
        let table = if post_clone {
            "post_clone_admissions"
        } else {
            "forgejo_review_admissions"
        };
        let sql = format!(
            "WITH j AS (UPDATE {table} SET handoff_gateway=$3 WHERE tenant_id=$1 AND task_id=$2 AND parent_task_id=$4 AND (handoff_gateway IS NULL OR handoff_gateway=$3) RETURNING task_id) SELECT to_jsonb(j) FROM j"
        );
        one(
            &mut c,
            &sql,
            &[
                Some(seed.tenant),
                Some(child),
                Some(&address.to_string()),
                Some(seed.task),
            ],
        )?
        .ok_or(Error::Conflict)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(ready(&locked, child))
    }
}

fn ready(task: &Object, child: &str) -> Option<String> {
    let Some(Value::Object(metadata)) = task.get("metadata") else {
        return None;
    };
    matches!(metadata.get("session_id"),Some(Value::String(id)) if !id.is_empty())
        .then(|| child.into())
}

fn valid_transition(parent: &Object, child: &Object) -> Result<bool, Error> {
    let Some(Value::Object(meta)) = parent.get("metadata") else {
        return Err(Error::Invalid);
    };
    Ok(matches!(
        (
            text(meta, "workflow_stage")?,
            text(child, "workflow_stage")?
        ),
        (Some("code" | "fix"), Some("review")) | (Some("review"), Some("fix"))
    ))
}

fn validate_clone(
    c: &mut super::Session,
    receipt: &Object,
    parent: &Object,
    child: &Object,
) -> Result<(), Error> {
    let current = one(c,"SELECT to_jsonb(j) FROM post_clone_admissions j WHERE tenant_id=$1 AND parent_task_id=$2 FOR SHARE",&[text(receipt,"tenant_id")?,text(parent,"id")?])?.ok_or(Error::Conflict)?;
    for field in [
        "tenant_id",
        "parent_task_id",
        "task_id",
        "run_id",
        "workspace_id",
    ] {
        if current.get(field) != receipt.get(field) {
            return Err(Error::Conflict);
        }
    }
    let Some(Value::Object(meta)) = child.get("metadata") else {
        return Err(Error::Invalid);
    };
    if text(parent, "agent_type")? != Some("clone_repo")
        || text(parent, "status")? != Some("completed")
        || text(meta, "post_clone_parent_task_id")? != text(parent, "id")?
        || text(receipt, "workspace_id")? != text(parent, "workspace_id")?
        || text(receipt, "workspace_id")? != text(child, "workspace_id")?
    {
        return Err(Error::Conflict);
    }
    one(c,"SELECT jsonb_build_object('id',id) FROM task_runs WHERE id=$1 AND task_id=$2 AND tenant_id=$3",
        &[text(receipt,"run_id")?,text(child,"id")?,text(receipt,"tenant_id")?])?.ok_or(Error::Conflict)?;
    Ok(())
}
