//! Authorized cluster reconciliation with durable scheduler metadata.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    cron::{self, Cluster, ClusterError, ReconcileError},
    json::Value,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};

pub struct Request<'a> {
    pub job_id: &'a str,
    pub backend: &'a cron::Runtime,
    pub config: &'a cron::Config,
    pub now: &'a Timestamp,
}
/// Holds the owned job lock through the cluster operation and metadata commit.
/// An uncertain outcome must be reconciled using the deterministic resource name;
/// a failed metadata commit cannot undo a successful cluster mutation.
pub fn reconcile(
    services: Services<'_>,
    identity: &impl IdentityVerifier,
    request: Request<'_>,
    cluster: &mut impl Cluster,
) -> Result<cron::Reconciled, Error> {
    let (tenant, _) = authorize(identity, &services, "cronjobs:write").map_err(|r| {
        if r.status == 503 {
            Error::Unavailable
        } else {
            Error::Forbidden
        }
    })?;
    if request.job_id.is_empty() || request.job_id.len() > 1024 || request.job_id.contains('\0') {
        return Err(Error::Invalid);
    }
    if request.backend.active(true, cluster.ready()) != Ok(cron::Driver::Knative) {
        return Err(Error::Unavailable);
    }
    let mut conn = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.query("SET LOCAL statement_timeout='15s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let row = one(
        &mut conn,
        "SELECT to_jsonb(j) FROM cronjobs j WHERE id::text=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(request.job_id), Some(&tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let owner = one(&mut conn, "SELECT jsonb_build_object('namespace',to_jsonb(t)->'k8s_namespace') FROM tenants t WHERE id=$1 FOR SHARE", &[Some(&tenant)])?.ok_or(Error::Forbidden)?;
    let namespace = request
        .backend
        .namespace(Some(&tenant), |_| {
            text(&owner, "namespace")
                .map(|v| v.map(str::to_owned))
                .map_err(|_| cron::RuntimeError::TenantLookupFailed)
        })
        .map_err(|_| Error::Unavailable)?
        .name;
    // Moving a resource between namespaces requires explicit old-resource cleanup.
    if text(&row, "scheduler_namespace")?.is_some_and(|s| s != namespace) {
        return Err(Error::Conflict);
    }
    let name = cron::resource_name(request.job_id);
    if text(&row, "scheduler_resource_name")?.is_some_and(|s| s != name) {
        return Err(Error::Conflict);
    }
    if row
        .get("deletion_requested_at")
        .is_some_and(|v| *v != Value::Null)
    {
        let (deleting_tenant, _) =
            authorize(identity, &services, "cronjobs:delete").map_err(|_| Error::Forbidden)?;
        if deleting_tenant != tenant {
            return Err(Error::Forbidden);
        }
        match cron::delete(request.backend, request.job_id, &namespace, cluster) {
            Ok(true) => (),
            Err(ReconcileError::Cluster(ClusterError::OutcomeUnknown)) => {
                return Err(Error::OutcomeUnknown);
            }
            Err(ReconcileError::Cluster(ClusterError::Forbidden)) => return Err(Error::Forbidden),
            _ => return Err(Error::Unavailable),
        }
        one(&mut conn,"WITH removed AS (DELETE FROM cronjobs WHERE id::text=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(removed) FROM removed",&[Some(request.job_id),Some(&tenant)])
            .map_err(|_|Error::OutcomeUnknown)?.ok_or(Error::OutcomeUnknown)?;
        command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(cron::Reconciled {
            job_id: request.job_id.into(),
            action: cron::Action::Deleted,
            namespace,
            resource_name: name,
        });
    }
    let expression = text(&row, "cron_expression")?.ok_or(Error::Invalid)?;
    let zone = text(&row, "timezone")?.unwrap_or("UTC");
    let enabled = match row.get("enabled") {
        Some(Value::Bool(value)) => *value,
        _ => return Err(Error::Invalid),
    };
    let reconciled = cron::reconcile(
        request.backend,
        request.config,
        cron::Job {
            id: request.job_id,
            expression,
            timezone: Some(zone),
            enabled,
            tenant: Some(&tenant),
            namespace: &namespace,
        },
        cluster,
    )
    .map_err(|e| match e {
        ReconcileError::Cluster(ClusterError::OutcomeUnknown) => Error::OutcomeUnknown,
        ReconcileError::Cluster(ClusterError::Forbidden) => Error::Forbidden,
        ReconcileError::Cluster(ClusterError::Conflict) => Error::Conflict,
        _ => Error::Unavailable,
    })?;
    one(&mut conn, "WITH changed AS (UPDATE cronjobs SET scheduler_namespace=$3,scheduler_resource_name=$4,scheduler_last_synced_at=$5::timestamptz WHERE id::text=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(changed) FROM changed", &[Some(request.job_id),Some(&tenant),Some(&namespace),Some(&name),Some(&request.now.isoformat())])
        .map_err(|_|Error::OutcomeUnknown)?.ok_or(Error::OutcomeUnknown)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(reconciled)
}

pub struct Page<'a> {
    pub backend: &'a cron::Runtime,
    pub config: &'a cron::Config,
    pub now: &'a Timestamp,
    pub after: Option<&'a str>,
    pub limit: u32,
}
#[derive(Debug, Default)]
pub struct Report {
    pub reconciled: Vec<cron::Reconciled>,
    pub failed: Vec<(String, Error)>,
    pub halted: Option<(String, Error)>,
    pub next_cursor: Option<String>,
}
struct Pinned<'a, I> {
    identity: &'a I,
    tenant: &'a str,
}
impl<I: IdentityVerifier> IdentityVerifier for Pinned<'_, I> {
    fn verify(&self) -> Result<crate::json::Object, crate::protocol::rpc::tasks::AccessError> {
        let claims = self.identity.verify()?;
        if claims.get("tenant_id") != Some(&Value::String(self.tenant.into())) {
            return Err(crate::protocol::rpc::tasks::AccessError::Unauthenticated);
        }
        Ok(claims)
    }
}
/// Live keyset traversal, including disabled jobs so their resources are suspended.
/// Every mutation rechecks identity/OPA and locks the current job. An uncertain
/// mutation or loss of authorization stops the page; never auto-resume it.
pub fn reconcile_page(
    services: Services<'_>,
    identity: &impl IdentityVerifier,
    page: Page<'_>,
    cluster: &mut impl Cluster,
) -> Result<Report, Error> {
    if !(1..=100).contains(&page.limit)
        || page
            .after
            .is_some_and(|v| v.len() > 1024 || v.contains('\0'))
    {
        return Err(Error::Invalid);
    }
    let (tenant, _) = authorize(identity, &services, "cronjobs:write").map_err(|r| {
        if r.status == 503 {
            Error::Unavailable
        } else {
            Error::Forbidden
        }
    })?;
    if page.backend.active(true, cluster.ready()) != Ok(cron::Driver::Knative) {
        return Err(Error::Unavailable);
    }
    let mut conn = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let mut candidates = super::execution_claim::rows(
        &mut conn,
        "SELECT jsonb_build_object('id',id::text) FROM cronjobs WHERE tenant_id=$1 AND ($2::text IS NULL OR id::text>$2) ORDER BY id::text LIMIT $3::integer",
        &[
            Some(&tenant),
            page.after,
            Some(&(page.limit + 1).to_string()),
        ],
    )?;
    command(&mut conn, "ROLLBACK", Transaction::Idle)?;
    drop(conn);
    let more = candidates.len() > page.limit as usize;
    candidates.truncate(page.limit as usize);
    let mut report = Report::default();
    if more {
        report.next_cursor = candidates
            .last()
            .and_then(|row| text(row, "id").ok().flatten())
            .map(str::to_owned);
    }
    let pinned = Pinned {
        identity,
        tenant: &tenant,
    };
    for row in candidates {
        let id = text(&row, "id")?.ok_or(Error::Unavailable)?;
        match reconcile(
            Services {
                database: services.database,
                opa: services.opa,
                roles: services.roles,
            },
            &pinned,
            Request {
                job_id: id,
                backend: page.backend,
                config: page.config,
                now: page.now,
            },
            cluster,
        ) {
            Ok(result) => report.reconciled.push(result),
            Err(error @ (Error::OutcomeUnknown | Error::Forbidden | Error::Unavailable)) => {
                report.halted = Some((id.into(), error));
                report.next_cursor = None;
                break;
            }
            Err(error) => report.failed.push((id.into(), error)),
        }
    }
    Ok(report)
}
