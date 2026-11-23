//! Authenticated, serialized merge execution and read-only crash recovery.
use super::{
    Session, Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    forgejo_merge_context::{self as context, Scope, State},
    forgejo_merge_journal::Journal,
    forgejo_runtime::verified,
};
use crate::{
    forgejo::{client::Client, merge_observation::Observation, merge_transport, publisher},
    http::Request,
    json::{Object, Value},
    policy::{Rule, input::build_input},
};
use std::net::SocketAddr;

pub struct Target<'a> {
    pub address: SocketAddr,
    pub api_base: &'a str,
    pub required: &'a [String],
    /// Pin scheduled work to the configured writer source, including recovery.
    pub source_task: Option<(&'a str, &'a str)>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Ineligible(&'static str),
    Unresolved,
    Merged {
        created: bool,
        receipt: merge_transport::Receipt,
    },
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(value)) => Ok(value),
        _ => Err(Error::Invalid),
    }
}
fn paused(scope: &Scope<'_>) -> bool {
    let pr = format!("{}#{}", scope.repository, scope.number);
    let issue = format!("{}#{}", scope.repository, scope.issue);
    std::env::var("FORGEJO_AUTOMATION_PAUSED_PRS")
        .unwrap_or_default()
        .split(',')
        .any(|v| v.trim().eq_ignore_ascii_case(&pr) || v.trim().eq_ignore_ascii_case(&issue))
}
fn proof(ready: context::Ready) -> Object {
    Object::from([
        ("source".into(), Value::Object(ready.source)),
        (
            "owner".into(),
            ready.owner.map_or(Value::Null, Value::Object),
        ),
        (
            "receipt".into(),
            ready.receipt.map_or(Value::Null, Value::Object),
        ),
    ])
}
fn remote<T>(result: Result<T, publisher::Error>, denied: Option<Error>) -> Result<T, Error> {
    if matches!(result, Err(publisher::Error::OutcomeUnknown)) {
        return Err(Error::OutcomeUnknown);
    }
    if let Some(error) = denied {
        return Err(error);
    }
    result.map_err(|e| match e {
        publisher::Error::Invalid => Error::Invalid,
        publisher::Error::Unavailable => Error::Unavailable,
        publisher::Error::OutcomeUnknown => Error::OutcomeUnknown,
    })
}
impl<A: Authenticate> Runtime<A> {
    /// Scope, gateway and merge policy are supplied by trusted configuration.
    /// Existing intents never authorize another POST, even when still open.
    pub fn merge_forgejo(
        &self,
        scope: &Scope<'_>,
        target: &Target<'_>,
        token: &str,
        credential: &Request,
    ) -> Result<Outcome, Error> {
        if target.address.to_string() != scope.gateway {
            return Err(Error::Invalid);
        }
        let initial = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&initial, "user_id")?.ok_or(Error::Forbidden)?;
        let user = || {
            let current = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
            if text(&current, "user_id")? != Some(subject) {
                return Err(Error::Forbidden);
            }
            Ok(current)
        };
        let authorize = |task: &Object| -> Result<(), Error> {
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
            let workspace = text(task, "workspace_id")?.ok_or(Error::Forbidden)?;
            let identity = self
                .authentication
                .authenticate(credential)
                .map_err(|_| Error::Forbidden)?;
            let bound = self.authorize_rule_workspace(&identity, workspace)?;
            if !bound.may_write() || bound.tenant_id() != scope.tenant {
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
        let local = || -> Result<State, Error> {
            if paused(scope) {
                return Ok(State::Ineligible("disabled-or-paused"));
            }
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let result = context::load(&mut c, scope, authorize);
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            result
        };
        let mut journal = Journal::open(&self.database, scope, target.api_base, || {
            user().map(|_| ())
        })?;
        let existing = journal.read(|| user().map(|_| ()))?;
        let client = Client::new(target.address, token, scope.repository, scope.native_task)
            .map_err(|_| Error::Invalid)?;
        let frozen = if let Some(row) = &existing {
            object(object(row, "request")?, "proof")?.clone()
        } else {
            if target.required.is_empty() {
                return Ok(Outcome::Ineligible("disabled-or-paused"));
            }
            match local()? {
                State::Ineligible(reason) => return Ok(Outcome::Ineligible(reason)),
                State::Ready(ready) => proof(ready),
            }
        };
        let source = object(&frozen, "source")?;
        let source_id = text(source, "id")?.ok_or(Error::Invalid)?;
        if let Some((expected, workspace)) = target.source_task
            && (expected != source_id || text(source, "workspace_id")? != Some(workspace))
        {
            return Err(Error::Conflict);
        }
        // Reconciliation checks current authority and bindings but does not
        // require a PR that was already merged to remain eligible for merging.
        let check_source = |current: &Object| -> Result<(), Error> {
            authorize(current)?;
            if text(current, "id")? != Some(source_id)
                || current.get("workspace_id") != source.get("workspace_id")
            {
                return Err(Error::Conflict);
            }
            let m = object(current, "metadata")?;
            let original = object(source, "metadata")?;
            for key in ["source", "repo", "issue_number", "forgejo_agent_task_id"] {
                if m.get(key) != original.get(key) {
                    return Err(Error::Conflict);
                }
            }
            if object(m, "forgejo_published_pr")?.get("number") != Some(&scope.number.into()) {
                return Err(Error::Conflict);
            }
            Ok(())
        };
        let authority = || -> Result<(), Error> {
            check_source(&read(source_id)?)?;
            if let Some(Value::Object(owner)) = frozen.get("owner") {
                let current = read(text(owner, "id")?.ok_or(Error::Invalid)?)?;
                authorize(&current)?;
                if current.get("workspace_id") != owner.get("workspace_id") {
                    return Err(Error::Conflict);
                }
            }
            Ok(())
        };
        let eligible = || -> Result<(), Error> {
            match local()? {
                State::Ready(ready) => {
                    if proof(ready) == frozen {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    }
                }
                _ => Err(Error::Conflict),
            }
        };
        let observe = || {
            let mut denied = None;
            let result = client.observe_merge(
                scope.number,
                scope.issue,
                target.required,
                scope.review_workspace.is_some(),
                || {
                    eligible().map_err(|e| {
                        denied = Some(e);
                        publisher::Error::Unavailable
                    })
                },
            );
            remote(result, denied)
        };
        let receipt = if existing.is_some() {
            let mut denied = None;
            let result = client.observe_merge_result(scope.number, scope.head, || {
                authority().map_err(|e| {
                    denied = Some(e);
                    publisher::Error::Unavailable
                })
            });
            match remote(result, denied)? {
                merge_transport::State::Merged(receipt) => receipt,
                merge_transport::State::Open | merge_transport::State::Closed => {
                    return Ok(Outcome::Unresolved);
                }
            }
        } else {
            let plan = match observe()? {
                Observation::Ineligible(reason) => return Ok(Outcome::Ineligible(reason)),
                Observation::Eligible(plan) if plan.head.eq_ignore_ascii_case(scope.head) => plan,
                _ => return Err(Error::Conflict),
            };
            let request = Object::from([
                ("proof".into(), Value::Object(frozen.clone())),
                ("body".into(), Value::Object(plan.body.clone())),
                (
                    "required".into(),
                    Value::Array(target.required.iter().cloned().map(Value::String).collect()),
                ),
            ]);
            if !journal.prepare(&request, eligible)? {
                return Ok(Outcome::Unresolved);
            }
            let mut first = true;
            let mut denied = None;
            let result = client.submit_merge(scope.number, scope.head, || {
                let check = (|| {
                    if first {
                        first = false;
                        if observe()?
                            != Observation::Eligible(crate::forgejo::merge_gate::Plan {
                                head: plan.head.clone(),
                                body: plan.body.clone(),
                            })
                        {
                            return Err(Error::Conflict);
                        }
                        eligible()
                    } else {
                        authority()
                    }
                })();
                check.map_err(|e| {
                    denied = Some(e);
                    publisher::Error::Unavailable
                })
            });
            remote(result, denied)?
        };
        let created = journal.confirm_with(&receipt, authority, |c: &mut Session| {
            let current = one(c,"SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",&[Some(source_id),Some(scope.tenant)])?.ok_or(Error::Forbidden)?;
            check_source(&current)?;
            c.query("UPDATE tasks SET metadata=jsonb_set(metadata,'{forgejo_published_pr,automerge_terminal}','true'),updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND metadata->'forgejo_published_pr'->>'automerge_terminal' IS DISTINCT FROM 'true'",&[Some(source_id),Some(scope.tenant)]).map_err(|_|Error::Unavailable)?;
            Ok(())
        })?;
        Ok(Outcome::Merged { created, receipt })
    }
}
