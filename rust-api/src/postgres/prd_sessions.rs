//! PRD chat history discovery through authoritative workspace/session ownership.
use super::{
    Transaction,
    conversations::Database,
    execution_claim::{Error, command, one, rows},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs,
};
use crate::{
    conversations::access,
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
};
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(path.strip_prefix("/v1/ralph/chat/sessions/")?)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let scope = || queue_runs::authorize(identity, &services, "ralph:read");
    let initial = match scope() {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let Some(workspace) = route(request.path()) else {
        return failure(404, "not_found");
    };
    let Some(limit) = limit(request) else {
        return failure(422, "invalid_session_query");
    };
    let result = (|| {
        let db = Database::from_config(services.database).map_err(|_| Error::Unavailable)?;
        let authorize = || {
            let binding = access::authorize_history_workspace(
                &workspace,
                identity,
                &db,
                services.opa,
                services.roles,
            )
            .map_err(|e| match e {
                access::Error::Unavailable => Error::Unavailable,
                _ => Error::Forbidden,
            })?;
            if !binding.may_read() || binding.tenant_id() != initial.0 {
                return Err(Error::Forbidden);
            }
            Ok(binding)
        };
        let binding = authorize()?;
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",&[Some(&workspace),Some(&initial.0),Some(binding.path())])?.ok_or(Error::Forbidden)?;
        let found = rows(
            &mut c,
            include_str!("../../sql/read_prd_sessions.sql"),
            &[Some(&workspace), Some(&initial.0), Some(&limit.to_string())],
        )?;
        if scope().map_err(|_| Error::Forbidden)? != initial
            || authorize()?.path() != binding.path()
        {
            return Err(Error::Forbidden);
        }
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        Ok(found)
    })();
    match result {
        Ok(found)
            if found
                .iter()
                .any(|r| r.get("oversized") == Some(&Value::Bool(true))) =>
        {
            failure(413, "sessions_too_large")
        }
        Ok(found) => no_store(Response::json(
            200,
            &Value::Object(Object::from([(
                "sessions".into(),
                Value::Array(found.into_iter().map(Value::Object).collect()),
            )])),
        )),
        Err(Error::Forbidden) => failure(403, "workspace_forbidden"),
        Err(_) => failure(503, "sessions_unavailable"),
    }
}
fn limit(r: &Request) -> Option<u32> {
    if !r.body.is_empty() {
        return None;
    }
    let mut limit = 50;
    let mut seen = false;
    for pair in r
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (k, v) = pair.split_once('=')?;
        let decode = crate::conversations::session_listing_http::decode;
        if seen || decode(k)? != "limit" {
            return None;
        }
        seen = true;
        limit = decode(v)?.parse().ok()?;
        if !(1..=200).contains(&limit) {
            return None;
        }
    }
    Some(limit)
}
