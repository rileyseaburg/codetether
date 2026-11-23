//! Workspace status from durable tenant-owned state; never contact stored ports.
use super::{
    Transaction,
    execution_claim::{command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::Value,
    policy::access::IdentityVerifier,
};
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/workspaces/")?
            .strip_suffix("/status")?,
    )
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, _) = match super::queue_runs::authorize(identity, &services, "codebases:read") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Err(r) = super::queue_runs::authorize(identity, &services, "sessions:read") {
        return r;
    }
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let Some(id) = route(request.path()) else {
        return failure(404, "not_found");
    };
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_workspace_status_request");
    }
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| super::execution_claim::Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let row = one(
            &mut c,
            include_str!("../../sql/workspace_agent_status.sql"),
            &[Some(&id), Some(&tenant)],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, super::execution_claim::Error>(row)
    })();
    match result {
        Ok(Some(row)) if row.get("__oversized") == Some(&Value::Bool(true)) => {
            failure(413, "workspace_status_too_large")
        }
        Ok(Some(row)) => no_store(Response::json(200, &Value::Object(row))),
        Ok(None) => failure(404, "workspace_not_found"),
        Err(_) => failure(503, "workspace_status_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_matches_a_single_workspace_segment() {
        assert_eq!(route("/v1/agent/workspaces/w/status").as_deref(), Some("w"));
        for path in [
            "/v1/agent/workspaces//status",
            "/v1/agent/workspaces/w/watch/status",
            "/v1/agent/workspaces/w/status/extra",
        ] {
            assert!(route(path).is_none());
        }
    }
}
