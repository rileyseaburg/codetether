//! Authorized rule evaluation using the shared runtime's task delivery paths.
use super::{
    conversation_runtime::Runtime, conversations::Database, execution_claim::Error,
    rule_dispatch::Trigger, rule_scan,
};
use crate::{
    conversations::{access, resume_notify},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
use std::cell::Cell;
pub struct Page<'a> {
    pub trigger: Trigger<'a>,
    pub after: Option<&'a str>,
    pub limit: u32,
    pub now: &'a Timestamp,
}
pub struct Report {
    pub evaluation: rule_scan::Report,
    pub workers_notified: u64,
    pub notification_failed: u64,
}
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
impl<A> Runtime<A> {
    pub(super) fn authorize_rule_workspace(
        &self,
        identity: &impl IdentityVerifier,
        workspace: &str,
    ) -> Result<access::WorkspaceBinding, Error> {
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        let tenant = match user.get("tenant_id") {
            Some(Value::String(s)) if !s.is_empty() => s,
            _ => return Err(Error::Forbidden),
        };
        let resource = Object::from([("tenant_id".into(), Value::String(tenant.clone()))]);
        for permission in ["automation:write", "tasks:write"] {
            let input = build_input(&user, permission, &resource, &self.roles)
                .map_err(|_| Error::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => (),
                Ok(false) => return Err(Error::Forbidden),
                Err(_) => return Err(Error::Unavailable),
            }
        }
        let config = &self.database;
        let database = Database::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| Error::Unavailable)?;
        access::authorize_workspace(
            workspace,
            &Verified(user),
            &database,
            &self.opa,
            &self.roles,
        )
        .map_err(|error| match error {
            access::Error::Unavailable => Error::Unavailable,
            _ => Error::Forbidden,
        })
    }

    /// Control-plane operation, not a public event-ingestion endpoint. The
    /// caller must authenticate the event source independently of its payload.
    /// Each page reauthorizes the operator and workspace; there is no cached
    /// grant across continuation calls.
    pub fn evaluate_rule_page(
        &self,
        identity: &impl IdentityVerifier,
        workspace: &str,
        page: Page<'_>,
    ) -> Result<Report, Error> {
        let binding = self.authorize_rule_workspace(identity, workspace)?;
        let config = &self.database;
        let notified = Cell::new(0_u64);
        let notification_failed = Cell::new(0_u64);
        let publish = |task: &crate::execution::AgentTask| {
            let delivery = Database::connect(
                &config.socket,
                &config.user,
                &config.database,
                config.timeout,
            )
            .map_err(|_| ())
            .and_then(|database| {
                let profiles = |tenant: &str, slug: &str| database.worker_profile(tenant, slug);
                let owns = |tenant: &str, worker: &str, workspace: &str| {
                    database
                        .worker_owns(tenant, worker, workspace)
                        .map_err(|_| ())
                };
                resume_notify::Notifier {
                    registry: &self.workers,
                    profiles: &profiles,
                    owns: &owns,
                }
                .publish_task(&binding, task)
                .map_err(|_| ())
            });
            match delivery {
                Ok(workers) => notified.set(notified.get().saturating_add(workers.len() as u64)),
                Err(()) => notification_failed.set(notification_failed.get().saturating_add(1)),
            }
            // Event publication remains independent from live worker delivery.
            self.execution_publisher.publish(task)
        };
        let evaluation = rule_scan::evaluate(
            config,
            &self.routing,
            rule_scan::Evaluation {
                workspace: &binding,
                trigger: page.trigger,
                after: page.after,
                limit: page.limit,
                now: page.now,
            },
            &publish,
        )?;
        Ok(Report {
            evaluation,
            workers_notified: notified.get(),
            notification_failed: notification_failed.get(),
        })
    }
}
