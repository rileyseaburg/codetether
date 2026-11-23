//! Atomic tenant-scoped task-queue and task-metric probes. Notifications follow confirmed commit.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::{
    broker::Broker,
    json::{self, Object, Value},
    timestamp::Timestamp,
};

#[derive(Clone, Debug)]
pub struct Event {
    pub kind: &'static str,
    pub data: Value,
    pub timestamp: Timestamp,
}
impl Event {
    pub fn publish(&self, broker: &Broker) -> Result<(), crate::broker::Error> {
        broker
            .publish(self.kind, self.data.clone(), &self.timestamp)
            .map(|_| ())
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub healthy: usize,
    pub degraded: usize,
    pub failed: usize,
    pub publication_failed: usize,
}
fn threshold(config: &Object, key: &str, default: u64) -> Result<u64, ()> {
    match config.get(key) {
        None => Ok(default),
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| ()),
        _ => Err(()),
    }
}
fn evaluate(config: Option<&Value>, pending: u64, stuck: u64) -> (&'static str, Value) {
    let parsed = (|| {
        let Some(Value::Object(config)) = config else {
            return Err(());
        };
        Ok((
            threshold(config, "max_pending", 50)?,
            threshold(config, "max_stuck", 5)?,
        ))
    })();
    let (max_pending, max_stuck) = match parsed {
        Ok(v) => v,
        Err(()) => {
            return (
                "failed",
                Value::Object(Object::from([(
                    "error".into(),
                    Value::String("Invalid task_queue thresholds".into()),
                )])),
            );
        }
    };
    let status = if stuck > max_stuck {
        "failed"
    } else if pending > max_pending {
        "degraded"
    } else {
        "healthy"
    };
    (
        status,
        Value::Object(Object::from([
            ("pending_tasks".into(), pending.into()),
            ("stuck_tasks".into(), stuck.into()),
        ])),
    )
}
/// Tenant is an authorized service grant, not caller-supplied request scope.
/// Each bounded batch locks due rows with SKIP LOCKED. An unknown commit yields
/// no notifications and must not be retried blindly. Publisher failure cannot
/// undo persisted results; live events are not a durable delivery guarantee.
pub fn sweep<E>(
    config: &Config,
    tenant: &str,
    now: &Timestamp,
    limit: u32,
    publish: impl Fn(&Event) -> Result<(), E>,
) -> Result<Report, Error> {
    sweep_with_http(config, tenant, now, limit, None, || Ok(()), publish)
}
#[derive(Default)]
pub struct Probes<'a> {
    pub http: Option<&'a crate::health_probe::Targets>,
    pub sql: Option<&'a super::health_sql_probe::Targets>,
}
pub fn sweep_with_http<E>(
    config: &Config, tenant: &str, now: &Timestamp, limit: u32,
    http: Option<&crate::health_probe::Targets>,
    authorize: impl FnMut() -> Result<(), Error>,
    publish: impl Fn(&Event) -> Result<(), E>,
) -> Result<Report, Error> {
    sweep_with_probes(config, tenant, now, limit, Probes { http, sql: None }, authorize, publish)
}
pub fn sweep_with_probes<E>(
    config: &Config, tenant: &str, now: &Timestamp, limit: u32,
    probes: Probes<'_>,
    mut authorize: impl FnMut() -> Result<(), Error>,
    publish: impl Fn(&Event) -> Result<(), E>,
) -> Result<Report, Error> {
    authorize()?;
    if tenant.is_empty()
        || tenant.len() > 1024
        || tenant.contains('\0')
        || !(1..=100).contains(&limit)
    {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect()
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let due = rows(
        &mut connection,
        "SELECT jsonb_build_object('id',id,'name',name,'check_type',check_type,'check_config',check_config) FROM health_checks WHERE tenant_id=$1 AND enabled AND (check_type IN ('task_queue','metric') OR ($4::boolean AND check_type='http') OR ($5::boolean AND check_type='db_query')) AND (next_check_at IS NULL OR next_check_at<=$2::timestamptz) ORDER BY next_check_at ASC NULLS FIRST,id LIMIT $3::integer FOR UPDATE SKIP LOCKED",
        &[
            Some(tenant),
            Some(&now.isoformat()),
            Some(&limit.to_string()),
            Some(if probes.http.is_some() { "true" } else { "false" }),
            Some(if probes.sql.is_some() { "true" } else { "false" }),
        ],
    )?;
    if due.is_empty() {
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        return Ok(Report::default());
    }
    let counts=one(&mut connection,
        "SELECT jsonb_build_object('pending',count(*) FILTER (WHERE status='pending'),'stuck',count(*) FILTER (WHERE status='running' AND started_at<$2::timestamptz-interval '300 seconds'),'completed',count(*) FILTER (WHERE status='completed'),'failed',count(*) FILTER (WHERE status='failed')) FROM tasks WHERE tenant_id=$1",
        &[Some(tenant),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    let count = |key: &str| -> Result<u64, Error> {
        let Some(Value::Number(n)) = counts.get(key) else {
            return Err(Error::Unavailable);
        };
        n.as_str().parse().map_err(|_| Error::Unavailable)
    };
    let (pending, stuck) = (count("pending")?, count("stuck")?);
    let (completed, failed) = (count("completed")?, count("failed")?);
    let mut report = Report::default();
    let mut events = Vec::new();
    let started = std::time::Instant::now();
    for row in due {
        // Bound a sweep even when several configured gateways are unavailable.
        // Unprocessed rows retain their due time for the next sweep.
        if started.elapsed() >= std::time::Duration::from_secs(30) { break; }
        let id = text(&row, "id")?.ok_or(Error::Unavailable)?;
        let name = text(&row, "name")?.ok_or(Error::Unavailable)?;
        authorize()?;
        let (status, result) = if text(&row, "check_type")? == Some("http") {
            probes.http.ok_or(Error::Invalid)?.evaluate(tenant, row.get("check_config"))
        } else if text(&row, "check_type")? == Some("db_query") {
            probes.sql.ok_or(Error::Invalid)?.evaluate(tenant, row.get("check_config"))
        } else if text(&row, "check_type")? == Some("metric") {
            super::health_metric::evaluate(row.get("check_config"), pending, stuck, completed, failed)
        } else { evaluate(row.get("check_config"), pending, stuck) };
        one(&mut connection,
            "WITH updated AS (UPDATE health_checks SET last_checked_at=$3::timestamptz,next_check_at=$3::timestamptz+make_interval(secs=>GREATEST(COALESCE(interval_seconds,300),10)),last_status=$4,last_result=$5::jsonb,consecutive_failures=CASE WHEN $4='healthy' THEN 0 ELSE LEAST(GREATEST(COALESCE(consecutive_failures,0),0)::bigint+1,2147483647)::integer END,updated_at=$3::timestamptz WHERE id=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(updated) FROM updated",
            &[Some(id),Some(tenant),Some(&now.isoformat()),Some(status),Some(&json::encode(&result))])?.ok_or(Error::Unavailable)?;
        let kind = match status {
            "healthy" => {
                report.healthy += 1;
                "health.check.passed"
            }
            "degraded" => {
                report.degraded += 1;
                "health.check.degraded"
            }
            _ => {
                report.failed += 1;
                "health.check.failed"
            }
        };
        events.push(Event {
            kind,
            timestamp: now.clone(),
            data: Value::Object(Object::from([
                ("health_check_id".into(), Value::String(id.into())),
                ("health_check_name".into(), Value::String(name.into())),
                ("tenant_id".into(), Value::String(tenant.into())),
                ("status".into(), Value::String(status.into())),
                ("result".into(), result),
                ("timestamp".into(), Value::String(now.isoformat())),
            ])),
        });
    }
    authorize()?;
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    for event in events {
        if publish(&event).is_err() {
            report.publication_failed += 1;
        }
    }
    Ok(report)
}
