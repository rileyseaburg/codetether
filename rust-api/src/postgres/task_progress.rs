//! Latest durable task progress, protected by task ownership and read policy.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
    usage::Config,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};

pub fn route(path: &str) -> Option<String> {
    let tail = path
        .strip_prefix("/v1/worker/tasks/")
        .or_else(|| path.strip_prefix("/v1/agent/tasks/"))?;
    crate::conversations::worker_sync_http::segment(tail.strip_suffix("/progress")?)
}

pub fn read(
    config: &Config,
    tenant: &str,
    task: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Object>, Error> {
    if tenant.is_empty() || task.is_empty() || task.len() > 1024 || task.contains('\0') {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let Some(resource) = one(
        &mut c,
        "SELECT jsonb_build_object('id',id,'tenant_id',tenant_id,'status',status,'type','task') FROM tasks WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(task), Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    authorize(&resource)?;
    let found = one(
        &mut c,
        include_str!("../../sql/read_task_progress.sql"),
        &[Some(task), Some(tenant)],
    )?;
    if found
        .as_ref()
        .is_some_and(|v| json::encode(&Value::Object(v.clone())).len() > 1024 * 1024)
    {
        return Err(Error::Invalid);
    }
    authorize(&resource)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(found)
}

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Option<Response> {
    let task = route(request.path())?;
    let user = match identity.verify() {
        Ok(user) => user,
        Err(e) => return Some(access_failure(e)),
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return Some(failure(403, "tenant_required"));
    };
    if tenant.is_empty() {
        return Some(failure(403, "tenant_required"));
    }
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return Some(r);
    }
    if request.target.contains('?') || !request.body.is_empty() {
        return Some(failure(422, "invalid_progress_query"));
    }
    Some(
        match read(services.database, tenant, &task, |resource| {
            if identity.verify().map_err(|_| Error::Forbidden)? != user {
                return Err(Error::Forbidden);
            }
            let input = build_input(&user, "tasks:read", resource, services.roles)
                .map_err(|_| Error::Forbidden)?;
            match services.opa.evaluate(Rule::Access, &input) {
                Ok(true) => Ok(()),
                Ok(false) => Err(Error::Forbidden),
                Err(_) => Err(Error::Unavailable),
            }
        }) {
            Ok(Some(progress)) => no_store(Response::json(200, &Value::Object(progress))),
            Ok(None) => failure(404, "task_progress_not_found"),
            Err(Error::Forbidden) => failure(403, "forbidden"),
            Err(Error::Invalid) => failure(422, "invalid_task_progress"),
            Err(_) => failure(503, "task_progress_unavailable"),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn progress_routes_require_a_single_task_segment() {
        for prefix in ["/v1/worker/tasks/", "/v1/agent/tasks/"] {
            assert_eq!(
                route(&format!("{prefix}task-1/progress")),
                Some("task-1".into())
            );
            for tail in [
                "/progress",
                "one/two/progress",
                "one%2ftwo/progress",
                "one/progress/more",
            ] {
                assert_eq!(route(&format!("{prefix}{tail}")), None);
            }
        }
    }
}
