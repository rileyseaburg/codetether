//! Live-authorized, bounded Ralph sweeps through the shared task publishers.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    conversations::Database,
    execution_claim::{Error, command, rows, text},
    loop_http::Services,
    ralph_tick,
};
use crate::{
    conversations::resume_notify, json::Value, policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::cell::Cell;
pub struct Page<'a> {
    pub after: Option<&'a str>,
    pub limit: u32,
    pub now: &'a Timestamp,
}
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub processed: u64,
    pub dispatched: u64,
    pub publication_failed: u64,
    pub notification_failed: u64,
    pub failed: Vec<(String, Error)>,
    pub next_cursor: Option<String>,
    pub halted: Option<(String, Error)>,
}
impl<A> Runtime<A> {
    pub fn evaluate_ralph_page(
        &self,
        identity: &impl IdentityVerifier,
        workspace: &str,
        page: Page<'_>,
    ) -> Result<Report, Error> {
        if !(1..=100).contains(&page.limit)
            || page.after.is_some_and(|s| s.is_empty() || s.len() > 1024)
        {
            return Err(Error::Invalid);
        }
        let services = Services {
            database: &self.database,
            opa: &self.opa,
            roles: &self.roles,
        };
        let permit = || {
            super::queue_runs::authorize(identity, &services, "ralph:write").map_err(|r| {
                if r.status == 503 {
                    Error::Unavailable
                } else {
                    Error::Forbidden
                }
            })
        };
        let (tenant, user) = permit()?;
        let binding = self.authorize_rule_workspace(identity, workspace)?;
        if binding.tenant_id() != tenant {
            return Err(Error::Forbidden);
        }
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let mut candidates = rows(
            &mut c,
            "SELECT jsonb_build_object('id',id) FROM ralph_runs WHERE tenant_id=$1 AND workspace_id=$2 AND status IN ('pending','running') AND created_at<=$3::timestamptz AND ($4::text IS NULL OR id>$4) ORDER BY id LIMIT $5::int",
            &[
                Some(&tenant),
                Some(workspace),
                Some(&page.now.isoformat()),
                page.after,
                Some(&(page.limit + 1).to_string()),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        drop(c);
        let more = candidates.len() > page.limit as usize;
        candidates.truncate(page.limit as usize);
        let failures = Cell::new(0_u64);
        let publish = |task: &crate::execution::AgentTask| {
            let notified = Database::from_config(&self.database)
                .map_err(|_| ())
                .and_then(|db| {
                    let profiles = |tenant: &str, slug: &str| db.worker_profile(tenant, slug);
                    let owns = |tenant: &str, worker: &str, workspace: &str| {
                        db.worker_owns(tenant, worker, workspace).map_err(|_| ())
                    };
                    resume_notify::Notifier {
                        registry: &self.workers,
                        profiles: &profiles,
                        owns: &owns,
                    }
                    .publish_task(&binding, task)
                    .map_err(|_| ())
                });
            if notified.is_err() {
                failures.set(failures.get() + 1)
            }
            self.execution_publisher.publish(task)
        };
        let authorize = || {
            if permit()? != (tenant.clone(), user.clone()) {
                return Err(Error::Forbidden);
            }
            let current = self.authorize_rule_workspace(identity, workspace)?;
            if current.tenant_id() != binding.tenant_id() || current.path() != binding.path() {
                return Err(Error::Forbidden);
            }
            Ok(())
        };
        let mut report = Report::default();
        for candidate in candidates {
            if super::finops_guard::check(&self.database, &tenant, page.now)?.get("allowed")
                != Some(&Value::Bool(true))
            {
                return Err(Error::Forbidden);
            }

            let id = text(&candidate, "id")?.ok_or(Error::Invalid)?.to_owned();
            match ralph_tick::tick(
                &self.database,
                &self.routing,
                ralph_tick::Request {
                    workspace: &binding,
                    run_id: &id,
                    now: page.now,
                },
                &publish,
                authorize,
            ) {
                Ok(result) => {
                    report.processed += 1;
                    report.dispatched += result.created.len() as u64;
                    report.publication_failed += result
                        .created
                        .iter()
                        .filter(|c| c.publication.is_err())
                        .count() as u64;
                }
                Err(e @ Error::Invalid) | Err(e @ Error::Conflict) => {
                    report.failed.push((id.clone(), e))
                }
                Err(e) => {
                    report.halted = Some((id, e));
                    break;
                }
            }
            report.next_cursor = Some(id);
        }
        if !more {
            report.next_cursor = None
        }
        report.notification_failed = failures.get();
        Ok(report)
    }
}
