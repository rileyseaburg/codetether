//! Bounded inventory-to-journal adoption. Never deletes Kubernetes resources.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    knative_cleanup::Scope,
    knative_cleanup_legacy::{self as legacy, Candidate},
    usage::Config,
};
use crate::{
    http::client::LocalClient,
    json::{self, Value},
    knative_worker::inventory::Pager,
    timestamp::Timestamp,
};
#[derive(Default, Debug)]
pub struct Report {
    pub observed: u32,
    pub adopted: u32,
    pub skipped: u32,
    pub failed: u32,
}
pub fn run(
    config: &Config,
    gateway: &LocalClient,
    tenant: &str,
    namespace: &str,
    cutoff: &Timestamp,
    limit: u32,
    mut authorize: impl FnMut() -> bool,
) -> Result<Report, Error> {
    if !(1..=64).contains(&limit) {
        return Err(Error::Invalid);
    }
    let mut pager = Pager::new(namespace, tenant, 128).map_err(|_| Error::Invalid)?;
    let mut report = Report::default();
    while !pager.complete() && report.adopted < limit {
        let workers = pager.next(gateway, &mut authorize).map_err(|e| match e {
            crate::knative_worker::inventory::Error::Forbidden => Error::Forbidden,
            _ => Error::Unavailable,
        })?;
        for worker in workers {
            if report.adopted == limit {
                break;
            }
            if !authorize() {
                return Err(Error::Forbidden);
            }
            report.observed += 1;
            let mut c = config.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let recorded=one(&mut c,"SELECT jsonb_build_object('recorded',true) FROM knative_cleanup_operations WHERE tenant_id=$1 AND workspace_id=$2 AND session_id=$3 AND (phase<>'completed' OR (namespace=$4 AND kube_address=$5 AND service_uid=$6)) LIMIT 1",&[Some(tenant),Some(&worker.workspace),Some(&worker.session),Some(namespace),Some(&gateway.address().to_string()),Some(&worker.observation.uid)])?.is_some();
            let terminated = one(
                &mut c,
                "SELECT jsonb_build_object('terminated',true) FROM sessions s JOIN workspaces w ON w.id=s.workspace_id WHERE s.id=$1 AND w.id=$2 AND w.tenant_id=$3 AND (s.tenant_id=$3 OR s.tenant_id IS NULL) AND s.worker_status='terminated' AND s.knative_service_name IS NOT NULL",
                &[Some(&worker.session), Some(&worker.workspace), Some(tenant)],
            )?.is_some();
            let orphan = one(&mut c, "SELECT jsonb_build_object('orphan',true) WHERE NOT EXISTS(SELECT 1 FROM sessions WHERE id=$1)", &[Some(&worker.session)])?.is_some();
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            drop(c);
            let created = Timestamp::from_value(&Value::String(worker.created_at))
                .map_err(|_| Error::Invalid)?;
            if recorded || (!terminated && created.elapsed_utc_micros(cutoff) >= 0) {
                report.skipped += 1;
                continue;
            }
            let identity = Value::Array(
                [
                    tenant,
                    namespace,
                    &worker.workspace,
                    &worker.session,
                    &worker.observation.uid,
                    &gateway.address().to_string(),
                ]
                .iter()
                .map(|s| Value::String((*s).into()))
                .collect(),
            );
            let key = format!(
                "inventory-{}",
                crate::hash::sha256(json::encode(&identity).as_bytes())
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
            match legacy::admit(
                config,
                gateway,
                Candidate {
                    orphan,
                    scope: Scope {
                        tenant,
                        workspace: &worker.workspace,
                        session: &worker.session,
                        key: &key,
                    },
                    namespace,
                    service_uid: Some(&worker.observation.uid),
                    idle_before: cutoff,
                },
                &mut authorize,
            ) {
                Ok(_) => report.adopted += 1,
                Err(Error::Forbidden | Error::Conflict) => report.skipped += 1,
                Err(_) => report.failed += 1,
            }
        }
    }
    Ok(report)
}

/// Inspect stale database references too: absent Services cannot appear in a list.
pub fn database_references(
    config: &Config,
    gateway: &LocalClient,
    tenant: &str,
    namespace: &str,
    cutoff: &Timestamp,
    limit: u32,
    mut authorize: impl FnMut() -> bool,
) -> Result<Report, Error> {
    if !(1..=64).contains(&limit) {
        return Err(Error::Invalid);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let candidates = super::execution_claim::rows(
        &mut c,
        include_str!("../../sql/knative_cleanup_references.sql"),
        &[
            Some(tenant),
            Some(&cutoff.isoformat()),
            Some(&limit.to_string()),
        ],
    )?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    drop(c);
    let mut report = Report::default();
    for row in candidates {
        if !authorize() {
            return Err(Error::Forbidden);
        }
        report.observed += 1;
        let workspace =
            super::execution_claim::text(&row, "workspace_id")?.ok_or(Error::Invalid)?;
        let session = super::execution_claim::text(&row, "session_id")?.ok_or(Error::Invalid)?;
        let key = format!(
            "reference-{}",
            crate::ids::Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated()
        );
        match legacy::admit(
            config,
            gateway,
            Candidate {
                orphan: false,
                scope: Scope {
                    tenant,
                    workspace,
                    session,
                    key: &key,
                },
                namespace,
                service_uid: None,
                idle_before: cutoff,
            },
            &mut authorize,
        ) {
            Ok(_) => report.adopted += 1,
            Err(Error::Conflict | Error::Forbidden) => report.skipped += 1,
            Err(_) => report.failed += 1,
        }
    }
    Ok(report)
}
