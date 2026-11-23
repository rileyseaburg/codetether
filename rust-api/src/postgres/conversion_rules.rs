//! Tenant-scoped rule delivery for durable conversion events.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    conversations::Database,
    execution_claim::{Error, command, one, rows, text},
    loop_http::Services,
    rule_dispatch::{self, Request, Trigger},
    stripe_instance,
};
use crate::{
    conversations::{access, resume_notify},
    ids::Uuid,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
#[derive(Default, Debug)]
pub struct Report {
    pub evaluated: u64,
    pub created: u64,
    pub publication_failed: u64,
    pub failed: u64,
}
#[derive(Default)]
pub struct Cursor(Option<(String, String, String)>);

/// Only the converted user's recorded tenant can supply matching rules. Global
/// admin authorization is checked before scanning and before each dispatch.
pub fn batch<A>(
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
    cursor: &mut Cursor,
) -> Result<Report, Error> {
    let services = Services {
        database: &runtime.database,
        opa: &runtime.opa,
        roles: &runtime.roles,
    };
    stripe_instance::authorize(&services, identity)?;
    let mut conn = runtime.database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let candidates = rows(
        &mut conn,
        "SELECT jsonb_build_object('conversion',c.id,'rule',r.id,'created_at',c.created_at::text) FROM conversion_events c JOIN users u ON u.id=c.user_id JOIN agent_rules r ON r.tenant_id=u.tenant_id JOIN workspaces w ON w.id=r.action->>'codebase_id' AND w.tenant_id=u.tenant_id WHERE c.created_at>=$1::timestamptz-interval '7 days' AND c.created_at<=$1::timestamptz AND r.enabled AND r.trigger_type='event' AND r.trigger_config->>'event_type'='conversion.'||c.event_type AND NOT EXISTS(SELECT 1 FROM rule_event_receipts e WHERE e.source='codetether.conversion' AND e.event_id=c.id AND e.rule_id=r.id) AND ($2::timestamptz IS NULL OR (c.created_at,c.id,r.id)>($2::timestamptz,$3::text,$4::text)) ORDER BY c.created_at,c.id,r.id LIMIT 50",
        &[
            Some(&now.isoformat()),
            cursor.0.as_ref().map(|c| c.0.as_str()),
            cursor.0.as_ref().map(|c| c.1.as_str()),
            cursor.0.as_ref().map(|c| c.2.as_str()),
        ],
    )?;
    command(&mut conn, "ROLLBACK", Transaction::Idle)?;
    drop(conn);
    if candidates.is_empty() {
        cursor.0 = None;
    }
    let mut report = Report::default();
    for row in candidates {
        stripe_instance::authorize(&services, identity)?;
        let conversion = text(&row, "conversion")?.ok_or(Error::Invalid)?;
        let rule = text(&row, "rule")?.ok_or(Error::Invalid)?;
        cursor.0 = Some((
            text(&row, "created_at")?.ok_or(Error::Invalid)?.into(),
            conversion.into(),
            rule.into(),
        ));
        let result = (|| {
            // Retain read locks on conversion and user ownership through the
            // dispatch transaction; a concurrent reassignment must wait.
            let mut ownership = runtime.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut ownership, "BEGIN", Transaction::InTransaction)?;
            let Some(event) = one(
                &mut ownership,
                "SELECT jsonb_build_object('tenant',u.tenant_id,'workspace',r.action->>'codebase_id','kind','conversion.'||c.event_type,'data',jsonb_build_object('event_type',c.event_type,'value_dollars',c.value_dollars,'user_id',c.user_id)) FROM conversion_events c JOIN users u ON u.id=c.user_id JOIN agent_rules r ON r.id=$2 AND r.tenant_id=u.tenant_id WHERE c.id=$1 FOR SHARE OF c,u",
                &[Some(conversion), Some(rule)],
            )?
            else {
                return Ok((false, false));
            };
            let tenant = text(&event, "tenant")?.ok_or(Error::Invalid)?;
            let workspace = text(&event, "workspace")?.ok_or(Error::Invalid)?;
            let kind = text(&event, "kind")?.ok_or(Error::Invalid)?;
            let data = event.get("data").ok_or(Error::Invalid)?;
            let database =
                Database::from_config(&runtime.database).map_err(|_| Error::Unavailable)?;
            let binding = access::authorize_system_automation_workspace(
                workspace,
                tenant,
                identity,
                &database,
                &runtime.opa,
                &runtime.roles,
            )
            .map_err(|e| match e {
                access::Error::Unavailable => Error::Unavailable,
                _ => Error::Forbidden,
            })?;
            let task = Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated();
            let run = Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated();
            let publish = |task: &crate::execution::AgentTask| {
                let profiles = |tenant: &str, slug: &str| database.worker_profile(tenant, slug);
                let owns = |tenant: &str, worker: &str, workspace: &str| {
                    database
                        .worker_owns(tenant, worker, workspace)
                        .map_err(|_| ())
                };
                let notified = resume_notify::Notifier {
                    registry: &runtime.workers,
                    profiles: &profiles,
                    owns: &owns,
                }
                .publish_task(&binding, task);
                let published = runtime.execution_publisher.publish(task);
                if notified.is_err() || published.is_err() {
                    Err(())
                } else {
                    Ok(())
                }
            };
            let created = rule_dispatch::dispatch_event_once(
                &runtime.database,
                &runtime.routing,
                Request {
                    workspace: &binding,
                    rule_id: rule,
                    run_id: &run,
                    task_id: &task,
                    now,
                    trigger: Trigger::Event { tenant, kind, data },
                },
                &publish,
                "codetether.conversion",
                conversion,
            )?;
            drop(ownership);
            Ok((
                created.is_some(),
                created.is_some_and(|c| c.publication.is_err()),
            ))
        })();
        match result {
            Ok((created, failed)) => {
                report.evaluated += 1;
                report.created += u64::from(created);
                report.publication_failed += u64::from(failed);
            }
            Err(Error::OutcomeUnknown | Error::Forbidden) => return Err(result.unwrap_err()),
            Err(_) => report.failed += 1,
        }
    }
    Ok(report)
}
