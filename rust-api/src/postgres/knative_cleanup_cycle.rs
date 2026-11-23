//! Bounded, tenant-scoped cleanup of workers with native provisioning receipts.
use super::{
    Transaction,
    execution_claim::{Error, command, rows, text},
    knative_cleanup::{self as journal, Plan, Scope},
    knative_cleanup_execute::{self as executor, Outcome},
    usage::Config,
};
use crate::{http::client::LocalClient, timestamp::Timestamp};
pub struct Options<'a> {
    pub tenant: &'a str,
    pub namespace: &'a str,
    pub idle_before: &'a Timestamp,
    pub limit: u32,
}
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Report {
    pub discovered: u32,
    pub adopted: u32,
    pub considered: u32,
    pub admitted: u32,
    pub pending: u32,
    pub progressed: u32,
    pub completed: u32,
    pub failed: u32,
}
/// One resource stage per candidate, never an unbounded deletion loop. Callers
/// authorize the configured tenant and must not infer credentials from a row.
pub fn run(
    config: &Config,
    gateway: &LocalClient,
    o: Options<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Report, Error> {
    if o.tenant.is_empty()
        || o.tenant.len() > 256
        || o.namespace.is_empty()
        || o.namespace.len() > 63
        || !(1..=64).contains(&o.limit)
    {
        return Err(Error::Invalid);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let candidates = rows(
        &mut c,
        include_str!("../../sql/knative_cleanup_candidates.sql"),
        &[
            Some(o.tenant),
            Some(o.namespace),
            Some(&gateway.address().to_string()),
            Some(&o.idle_before.isoformat()),
            Some(&o.limit.to_string()),
        ],
    )?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    drop(c);
    let mut report = Report::default();
    for row in candidates {
        if !authorize() {
            return Err(Error::Forbidden);
        }
        report.considered += 1;
        let get = |k| text(&row, k)?.ok_or(Error::Invalid);
        let scope = Scope {
            tenant: o.tenant,
            workspace: get("workspace_id")?,
            session: get("session_id")?,
            key: get("operation_key")?,
        };
        let address = gateway.address().to_string();
        let plan = Plan {
            orphan: row.get("orphan") == Some(&crate::json::Value::Bool(true)),
            kube_address: &address,
            scope,
            namespace: get("namespace")?,
            service_uid: text(&row, "service_uid")?,
            trigger_uid: text(&row, "trigger_uid")?,
            idle_before: o.idle_before,
        };
        if journal::admit(config, plan, &mut authorize).is_err() {
            report.failed += 1;
            continue;
        }
        if row.get("existing") == Some(&crate::json::Value::Bool(false)) {
            report.admitted += 1;
        }
        match executor::execute(config, gateway, scope, o.idle_before, &mut authorize) {
            Ok(Outcome::Pending) => report.pending += 1,
            Ok(Outcome::Progress) => report.progressed += 1,
            Ok(Outcome::Completed) => report.completed += 1,
            Err(_) => report.failed += 1,
        }
    }
    Ok(report)
}
