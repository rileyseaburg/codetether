//! Global marketing status from the runtime and durable cycle records.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    loop_runtime, playbook_execution,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/proactive/marketing/status";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    workers: &loop_runtime::Services,
    now: &Timestamp,
) -> Response {
    if let Err(error) = playbook_execution::authorize(&services, identity) {
        return failure(
            if error == Error::Forbidden { 403 } else { 503 },
            "marketing_status_denied",
        );
    }
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    if request.target != PATH || !request.body.is_empty() {
        return failure(422, "invalid_status_request");
    }
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let mut row=one(&mut c,"SELECT jsonb_build_object('last_cycle',(SELECT completed_at FROM marketing_automation_runs WHERE completed_at IS NOT NULL ORDER BY completed_at DESC,id DESC LIMIT 1),'last_report',(SELECT result->'report' FROM marketing_automation_runs WHERE jsonb_typeof(result->'report')='object' ORDER BY completed_at DESC NULLS LAST,id DESC LIMIT 1),'videos_this_week',COALESCE((SELECT CASE WHEN $1::timestamptz>=week_start+INTERVAL '7 days' THEN 0 ELSE reserved END FROM marketing_automation_quota WHERE singleton),0),'unresolved_runs',(SELECT count(*) FROM marketing_automation_runs WHERE status IN ('running','unknown')))",&[Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        let roas = match row.get("last_report") {
            Some(Value::Object(report)) => match report.get("adBrain") {
                Some(Value::Object(ad)) => ad.get("overallRoas").cloned().unwrap_or(Value::Null),
                _ => Value::Null,
            },
            _ => Value::Null,
        };
        row.insert("last_report_roas".into(), roas);
        let health = workers.marketing_health().unwrap_or_else(|| {
            Object::from([
                ("running".into(), Value::Bool(false)),
                ("enabled".into(), Value::Bool(false)),
            ])
        });
        for (key, value) in health.iter() {
            row.insert(key.clone(), value.clone());
        }
        let status = workers.marketing_status()?;
        row.insert(
            "halted".into(),
            Value::Bool(status.as_ref().is_some_and(|s| s.halted.is_some())),
        );
        row.insert(
            "last_run".into(),
            status
                .and_then(|s| s.last_run)
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        let budget = std::env::var("MARKETING_DAILY_BUDGET_DOLLARS")
            .ok()
            .map(|s| s.parse::<u64>())
            .transpose()
            .map_err(|_| Error::Invalid)?
            .unwrap_or(50);
        row.insert("daily_budget_dollars".into(), Value::from(budget));
        row.insert(
            "marketing_site_url".into(),
            Value::String(std::env::var("MARKETING_SITE_URL").unwrap_or_else(|_| "auto".into())),
        );
        Ok::<_, Error>(Value::Object(row))
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(_) => failure(503, "marketing_status_unavailable"),
    }
}
