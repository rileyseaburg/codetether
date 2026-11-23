//! Durable caller-asserted events, processed synchronously in bounded pages.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    execution_claim::{Error, command, one, rows, text},
    rule_dispatch::{self, Trigger},
};
use crate::{
    conversations::{access::WorkspaceBinding, resume_notify},
    ids::Uuid,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};

pub struct Event<'a> {
    pub id: &'a str,
    pub workspace: &'a str,
    pub kind: &'a str,
    pub data: &'a Value,
}
pub(super) fn owner(identity: &impl IdentityVerifier) -> Result<String, Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    match user.get("user_id") {
        Some(Value::String(id))
            if !id.is_empty() && id.len() <= 1024 && !id.chars().any(char::is_control) =>
        {
            Ok(id.clone())
        }
        _ => Err(Error::Forbidden),
    }
}
fn valid(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
impl<A> Runtime<A> {
    fn event_authority(
        &self,
        identity: &impl IdentityVerifier,
        event: &Event<'_>,
        expected: &str,
        tenant: &str,
    ) -> Result<WorkspaceBinding, Error> {
        let binding = self.authorize_rule_workspace(identity, event.workspace)?;
        if binding.tenant_id() != tenant || owner(identity)? != expected || !binding.may_write() {
            return Err(Error::Forbidden);
        }
        Ok(binding)
    }
    pub fn submit_rule_event(
        &self,
        identity: &impl IdentityVerifier,
        event: Event<'_>,
        now: &Timestamp,
    ) -> Result<Object, Error> {
        if !valid(event.id, 255)
            || !valid(event.workspace, 1024)
            || !valid(event.kind, 256)
            || json::encode(event.data).len() > 256 * 1024
        {
            return Err(Error::Invalid);
        }
        let actor = owner(identity)?;
        let binding = self.authorize_rule_workspace(identity, event.workspace)?;
        let tenant = binding.tenant_id().to_owned();
        self.event_authority(identity, &event, &actor, &tenant)?;
        let key = json::encode(&Value::Array(vec![
            Value::String(tenant.clone()),
            Value::String(actor.clone()),
        ]));
        let source = format!(
            "mcp:{}",
            crate::hash::sha256(key.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let data = json::encode(event.data);
        let mut conn = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let existing = one(
            &mut conn,
            "SELECT jsonb_build_object('id',event_id) FROM rule_event_inbox WHERE source=$1 AND event_id=$2 FOR UPDATE",
            &[Some(&source), Some(event.id)],
        )?;
        if existing.is_none() {
            one(&mut conn,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",&[Some(event.workspace),Some(&tenant),Some(binding.path())])?.ok_or(Error::Forbidden)?;
            let candidates = rows(
                &mut conn,
                "SELECT jsonb_build_object('id',id) FROM agent_rules WHERE tenant_id=$1 AND action->>'codebase_id'=$2 AND enabled AND trigger_type='event' AND trigger_config->>'event_type'=$3 ORDER BY id LIMIT 10001",
                &[Some(&tenant), Some(event.workspace), Some(event.kind)],
            )?;
            if candidates.len() > 10000 {
                return Err(Error::Invalid);
            }
            let rules: Vec<Value> = candidates
                .iter()
                .map(|r| {
                    text(r, "id").and_then(|id| {
                        id.map(|s| Value::String(s.into()))
                            .ok_or(Error::Unavailable)
                    })
                })
                .collect::<Result<_, _>>()?;
            let rules = json::encode(&Value::Array(rules));
            if rules.len() > 512 * 1024 {
                return Err(Error::Invalid);
            }
            one(
                &mut conn,
                "WITH inserted AS (INSERT INTO rule_event_inbox(source,event_id,tenant_id,owner_id,workspace_id,event_type,event_data,rule_ids) VALUES ($1,$2,$3,$4,$5,$6,$7::jsonb,$8::jsonb) ON CONFLICT DO NOTHING RETURNING event_id) SELECT to_jsonb(inserted) FROM inserted",
                &[
                    Some(&source),
                    Some(event.id),
                    Some(&tenant),
                    Some(&actor),
                    Some(event.workspace),
                    Some(event.kind),
                    Some(&data),
                    Some(&rules),
                ],
            )?;
        }
        let admitted=one(&mut conn,"SELECT jsonb_build_object('matches',tenant_id=$3 AND owner_id=$4 AND workspace_id=$5 AND event_type=$6 AND event_data=$7::jsonb) FROM rule_event_inbox WHERE source=$1 AND event_id=$2 FOR UPDATE",&[Some(&source),Some(event.id),Some(&tenant),Some(&actor),Some(event.workspace),Some(event.kind),Some(&data)])?.ok_or(Error::Unavailable)?;
        if admitted.get("matches") != Some(&Value::Bool(true)) {
            return Err(Error::Conflict);
        }
        self.event_authority(identity, &event, &actor, &tenant)?;
        command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        // Durable admission precedes every task effect. A crash can repeat a page,
        // but each rule's receipt commits atomically with its task or deliberate skip.
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let row=one(&mut conn,"SELECT jsonb_build_object('rules',rule_ids,'position',position) FROM rule_event_inbox WHERE source=$1 AND event_id=$2 FOR UPDATE",&[Some(&source),Some(event.id)])?.ok_or(Error::Unavailable)?;
        let integer = |key| match row.get(key) {
            Some(Value::Number(n)) => n.as_str().parse::<usize>().map_err(|_| Error::Unavailable),
            _ => Err(Error::Unavailable),
        };
        let mut position = integer("position")?;
        let Some(Value::Array(rules)) = row.get("rules") else {
            return Err(Error::Unavailable);
        };
        if position > rules.len() {
            return Err(Error::Unavailable);
        }
        let stop = position.saturating_add(100).min(rules.len());
        let started = std::time::Instant::now();
        while position < stop && started.elapsed() < std::time::Duration::from_secs(20) {
            let binding = self.event_authority(identity, &event, &actor, &tenant)?;
            let Value::String(rule) = &rules[position] else {
                return Err(Error::Unavailable);
            };
            let task = Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated();
            let run = Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated();
            let database = super::conversations::Database::from_config(&self.database)
                .map_err(|_| Error::Unavailable)?;
            let publish = |task: &crate::execution::AgentTask| {
                let profiles = |tenant: &str, slug: &str| database.worker_profile(tenant, slug);
                let owns = |tenant: &str, worker: &str, workspace: &str| {
                    database
                        .worker_owns(tenant, worker, workspace)
                        .map_err(|_| ())
                };
                // Durable pending-task polling remains available if live notification fails.
                let _ = resume_notify::Notifier {
                    registry: &self.workers,
                    profiles: &profiles,
                    owns: &owns,
                }
                .publish_task(&binding, task);
                self.execution_publisher.publish(task)
            };
            // A rule deleted or moved after the snapshot is a deliberate skip.
            let eligible = one(
                &mut conn,
                "SELECT jsonb_build_object('id',id) FROM agent_rules WHERE id=$1 AND tenant_id=$2 AND action->>'codebase_id'=$3",
                &[Some(rule), Some(&tenant), Some(event.workspace)],
            )?;
            if eligible.is_some() {
                rule_dispatch::dispatch_event_once(
                    &self.database,
                    &self.routing,
                    rule_dispatch::Request {
                        workspace: &binding,
                        rule_id: rule,
                        run_id: &run,
                        task_id: &task,
                        now,
                        trigger: Trigger::Event {
                            tenant: &tenant,
                            kind: event.kind,
                            data: event.data,
                        },
                    },
                    &publish,
                    &source,
                    event.id,
                )?;
            }
            position += 1;
        }
        self.event_authority(identity, &event, &actor, &tenant)?;
        one(&mut conn,"WITH updated AS (UPDATE rule_event_inbox SET position=$3::integer,updated_at=clock_timestamp() WHERE source=$1 AND event_id=$2 RETURNING event_id) SELECT to_jsonb(updated) FROM updated",&[Some(&source),Some(event.id),Some(&position.to_string())])?.ok_or(Error::Unavailable)?;
        command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(Object::from([
            ("event_id".into(), Value::String(event.id.into())),
            ("source".into(), Value::String(source)),
            (
                "status".into(),
                Value::String(
                    if position == rules.len() {
                        "complete"
                    } else {
                        "pending"
                    }
                    .into(),
                ),
            ),
            ("processed_rules".into(), Value::from(position as u64)),
            ("total_rules".into(), Value::from(rules.len() as u64)),
        ]))
    }
}

impl<A> Runtime<A> {
    /// Resume one page for this authenticated producer only. Stored event payloads
    /// do not grant permission to impersonate a different producer.
    pub fn resume_rule_event(
        &self,
        identity: &impl IdentityVerifier,
        workspace: &str,
        now: &Timestamp,
    ) -> Result<bool, Error> {
        let actor = owner(identity)?;
        let binding = self.authorize_rule_workspace(identity, workspace)?;
        if !binding.may_write() {
            return Err(Error::Forbidden);
        }
        let mut conn = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let row = one(
            &mut conn,
            "SELECT jsonb_build_object('id',event_id,'kind',event_type,'data',event_data) FROM rule_event_inbox WHERE tenant_id=$1 AND owner_id=$2 AND workspace_id=$3 AND position<jsonb_array_length(rule_ids) ORDER BY updated_at,event_id LIMIT 1",
            &[Some(binding.tenant_id()), Some(&actor), Some(workspace)],
        )?;
        command(&mut conn, "ROLLBACK", Transaction::Idle)?;
        let Some(row) = row else {
            return Ok(false);
        };
        let id = text(&row, "id")?.ok_or(Error::Unavailable)?;
        let kind = text(&row, "kind")?.ok_or(Error::Unavailable)?;
        let data = row.get("data").ok_or(Error::Unavailable)?;
        if owner(identity)? != actor {
            return Err(Error::Forbidden);
        }
        self.submit_rule_event(
            identity,
            Event {
                id,
                workspace,
                kind,
                data,
            },
            now,
        )?;
        Ok(true)
    }
}
