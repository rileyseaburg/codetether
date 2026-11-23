//! Authorized, bounded scheduled cronjob dispatch through runtime publishers.
use super::{
    conversation_runtime::Runtime, conversations::Database, cronjob_scan, execution_claim::Error,
};
use crate::{conversations::resume_notify, policy::access::IdentityVerifier, timestamp::Timestamp};
use std::cell::Cell;
pub struct Page<'a> {
    pub after: Option<&'a str>,
    pub limit: u32,
    pub now: &'a Timestamp,
}
pub struct Report {
    pub evaluation: cronjob_scan::Report,
    pub workers_notified: u64,
    pub notification_failed: u64,
}
impl<A> Runtime<A> {
    /// Reauthorize the operator, workspace and spending admission on every page.
    /// This is a control-plane operation; it does not create a public scheduler token bypass.
    pub fn evaluate_cronjob_page(
        &self,
        identity: &impl IdentityVerifier,
        workspace: &str,
        page: Page<'_>,
    ) -> Result<Report, Error> {
        super::queue_runs::authorize(
            identity,
            &super::loop_http::Services {
                database: &self.database,
                opa: &self.opa,
                roles: &self.roles,
            },
            "cronjobs:write",
        )
        .map_err(|r| {
            if r.status == 503 {
                Error::Unavailable
            } else {
                Error::Forbidden
            }
        })?;
        let binding = self.authorize_rule_workspace(identity, workspace)?;
        let budget = super::finops_guard::check(&self.database, binding.tenant_id(), page.now)?;
        if budget.get("allowed") != Some(&crate::json::Value::Bool(true)) {
            return Err(Error::Forbidden);
        }
        let config = &self.database;
        let notified = Cell::new(0_u64);
        let notification_failed = Cell::new(0_u64);
        let publish = |task: &crate::execution::AgentTask| {
            let delivery = Database::from_config(config)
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
        let evaluation = cronjob_scan::evaluate(
            config,
            &self.routing,
            cronjob_scan::Evaluation {
                workspace: &binding,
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
