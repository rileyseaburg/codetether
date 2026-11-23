//! Bounded health-to-rule execution through the shared authorized runtime.
use super::{
    conversation_runtime::Runtime,
    conversations::Database,
    execution_claim::Error,
    health_queue::{self, Event},
    rule_dispatch::Trigger,
    rule_runtime,
};
use crate::{
    conversations::access,
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
use std::{
    cell::RefCell,
    collections::{BTreeSet, VecDeque},
};
pub struct Sweep<'a> {
    /// Explicit workspaces whose rules this service is authorized to evaluate.
    pub workspaces: &'a [String],
    pub check_limit: u32,
    pub rule_page_size: u32,
    /// Total page budget across all resulting checks and workspaces.
    pub rule_page_budget: u32,
    pub now: &'a Timestamp,
}
#[derive(Clone, Debug)]
pub struct Continuation {
    pub workspace: String,
    pub health_check_id: String,
    pub after: Option<String>,
}
pub struct Evaluated {
    pub request: Continuation,
    pub result: Result<rule_runtime::Report, Error>,
}
pub struct Report {
    pub health: health_queue::Report,
    pub evaluated: Vec<Evaluated>,
    /// Unprocessed pages; retain these before scheduling another sweep.
    pub pending: VecDeque<Continuation>,
}
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
impl<A> Runtime<A> {
    /// Commit queue-health results, publish health events, then evaluate their
    /// rules. The caller owns scheduling and must retain pending continuations.
    /// Rule failures do not rewrite a committed health result. An uncertain rule
    /// commit halts page processing and leaves subsequent work pending.
    pub fn sweep_health_rules<E>(
        &self,
        identity: &impl IdentityVerifier,
        sweep: Sweep<'_>,
        publish: impl Fn(&Event) -> Result<(), E>,
    ) -> Result<Report, Error> {
        let tenant = self.authorize_health_scope(identity, &sweep)?;
        let db = &self.database;
        let pending = RefCell::new(VecDeque::new());
        let targets = crate::health_probe::Targets::from_env().map_err(|_| Error::Unavailable)?;
        let sql_targets = super::health_sql_probe::Targets::from_env().map_err(|_| Error::Unavailable)?;
        let probes = health_queue::Probes { http: targets.as_ref(), sql: sql_targets.as_ref() };
        let health = health_queue::sweep_with_probes(db, &tenant, sweep.now, sweep.check_limit, probes, || {
            if self.authorize_health_scope(identity, &sweep)? == tenant { Ok(()) } else { Err(Error::Forbidden) }
        }, |event| {
            // These envelopes were just constructed by the committed probe.
            if let Value::Object(data) = &event.data
                && let Some(Value::String(id)) = data.get("health_check_id")
            {
                pending
                    .borrow_mut()
                    .extend(sweep.workspaces.iter().map(|workspace| Continuation {
                        workspace: workspace.clone(),
                        health_check_id: id.clone(),
                        after: None,
                    }));
            }
            publish(event)
        })?;
        let mut report = self.resume_health_rules(
            identity,
            pending.into_inner(),
            sweep.rule_page_size,
            sweep.rule_page_budget,
            sweep.now,
        )?;
        report.health = health;
        Ok(report)
    }

    pub(super) fn authorize_health_scope(
        &self,
        identity: &impl IdentityVerifier,
        sweep: &Sweep<'_>,
    ) -> Result<String, Error> {
        if sweep.workspaces.is_empty()
            || sweep.workspaces.len() > 16
            || !(1..=100).contains(&sweep.check_limit)
            || !(1..=100).contains(&sweep.rule_page_size)
            || !(1..=100).contains(&sweep.rule_page_budget)
            || sweep
                .workspaces
                .iter()
                .any(|w| w.is_empty() || w.len() > 1024 || w.contains('\0'))
            || sweep.workspaces.iter().collect::<BTreeSet<_>>().len() != sweep.workspaces.len()
        {
            return Err(Error::Invalid);
        }
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        let tenant = match user.get("tenant_id") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => return Err(Error::Forbidden),
        };
        let resource = Object::from([("tenant_id".into(), Value::String(tenant.clone()))]);
        for permission in ["automation:write", "proactive:write", "tasks:write"] {
            let input = build_input(&user, permission, &resource, &self.roles)
                .map_err(|_| Error::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => (),
                Ok(false) => return Err(Error::Forbidden),
                Err(_) => return Err(Error::Unavailable),
            }
        }
        let db = &self.database;
        let database = Database::from_config(db)
            .map_err(|_| Error::Unavailable)?;
        let verified = Verified(user);
        // Check the complete requested scope before mutating any health row.
        for workspace in sweep.workspaces {
            access::authorize_workspace(workspace, &verified, &database, &self.opa, &self.roles)
                .map_err(|e| match e {
                    access::Error::Unavailable => Error::Unavailable,
                    _ => Error::Forbidden,
                })?;
        }
        drop(database);
        Ok(tenant)
    }

    /// Drain retained pages before taking a new health snapshot.
    pub fn resume_health_rules(
        &self,
        identity: &impl IdentityVerifier,
        mut pending: VecDeque<Continuation>,
        page_size: u32,
        budget: u32,
        now: &Timestamp,
    ) -> Result<Report, Error> {
        if pending.len() > 1600 || !(1..=100).contains(&page_size) || !(1..=100).contains(&budget) {
            return Err(Error::Invalid);
        }
        let mut evaluated = Vec::new();
        for _ in 0..budget {
            let Some(request) = pending.pop_front() else {
                break;
            };
            // Reverify the caller, rather than extending the initial grant.
            let result = self.evaluate_rule_page(
                identity,
                &request.workspace,
                rule_runtime::Page {
                    trigger: Trigger::Health {
                        check_id: &request.health_check_id,
                    },
                    after: request.after.as_deref(),
                    limit: page_size,
                    now,
                },
            );
            let mut halt = false;
            if let Ok(report) = &result {
                halt = report.evaluation.uncertain.is_some();
                if let Some(after) = &report.evaluation.next_cursor {
                    pending.push_back(Continuation {
                        after: Some(after.clone()),
                        ..request.clone()
                    });
                }
            }
            if halt {
                pending.push_front(request.clone());
            }
            evaluated.push(Evaluated { request, result });
            if halt {
                break;
            }
        }
        Ok(Report {
            health: health_queue::Report::default(),
            evaluated,
            pending,
        })
    }
}
