//! Tenant-authorized status for the existing Knative/queue dispatch API.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::Value,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PREFIX: &str = "/v1/tasks/dispatch/";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, _) = match super::queue_runs::authorize(identity, &services, "tasks:read") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let Some(id) = request
        .path()
        .strip_prefix(PREFIX)
        .and_then(crate::conversations::worker_sync_http::segment)
    else {
        return failure(422, "invalid_dispatch_id");
    };
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_dispatch_query");
    }
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        one(
            &mut c,
            "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
            &[Some(&tenant)],
        )?;
        let row = one(
            &mut c,
            "SELECT jsonb_build_object('task_id',id,'status',status,'title',title,'description',prompt,'result',result,'created_at',created_at) FROM tasks WHERE id=$1 AND tenant_id=$2",
            &[Some(&id), Some(&tenant)],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(row)
    })();
    match result {
        Ok(Some(mut row)) => {
            let Some(date) = row
                .get("created_at")
                .and_then(|v| Timestamp::from_value(v).ok())
            else {
                return failure(503, "invalid_dispatch_record");
            };
            row.insert("created_at".into(), Value::String(date.isoformat()));
            row.insert("event_id".into(), Value::Null);
            row.insert("dispatched_via_knative".into(), Value::Bool(false));
            row.insert("task_timeout_seconds".into(), Value::from(600_u64));
            let value = Value::Object(row);
            if crate::json::encode(&value).len() > 1024 * 1024 {
                return failure(413, "dispatch_response_too_large");
            }
            no_store(Response::json(200, &value))
        }
        Ok(None) => failure(404, "task_not_found"),
        Err(_) => failure(503, "dispatch_unavailable"),
    }
}
