//! Issue a bounded direct PUT capability; only verified sync marks completion.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    workspace_download::{Config, authorize, signing_time},
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/workspaces/")?
            .strip_suffix("/upload")?,
    )
}
fn size(r: &Request) -> Result<u64, Error> {
    if r.target.contains('?') || r.body.len() > 1024 {
        return Err(Error::Invalid);
    }
    let headers: Vec<_> = r
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("content-type"))
        .collect();
    if headers.len() != 1 || headers[0].value != b"application/json" {
        return Err(Error::Invalid);
    }
    let Value::Object(o) = json::parse(std::str::from_utf8(&r.body).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    if o.len() != 1 {
        return Err(Error::Invalid);
    }
    let Some(Value::Number(n)) = o.get("size_bytes") else {
        return Err(Error::Invalid);
    };
    let size = n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?;
    if !(1..=524288000).contains(&size) {
        return Err(Error::Invalid);
    }
    Ok(size)
}
pub fn handle(
    r: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    config: Option<&Config>,
    now: &Timestamp,
) -> Response {
    let result = (|| -> Result<Response, Error> {
        let id = route(r.path()).ok_or(Error::Invalid)?;
        let owner = authorize(
            identity,
            services.opa,
            services.roles,
            &id,
            "codebases:write",
        )?;
        if r.method != "POST" {
            return Ok(failure(405, "method_not_allowed"));
        }
        let size = size(r)?;
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='5s'")
            .map_err(|_| Error::Unavailable)?;
        one(
            &mut c,
            "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
            &[Some(&owner.0)],
        )?;
        let row=one(&mut c,"SELECT jsonb_build_object('minio_path',w.minio_path) FROM workspaces w WHERE w.id=$1 AND w.tenant_id=$2 AND w.status IS DISTINCT FROM 'pending_registration' FOR SHARE",&[Some(&id),Some(&owner.0)])?.ok_or(Error::Conflict)?;
        let key = format!("workspaces/{id}.tar.gz");
        if text(&row, "minio_path")?.is_some_and(|p| p != key) {
            return Ok(failure(409, "workspace_object_requires_explicit_migration"));
        }
        let config = config.ok_or(Error::Unavailable)?;
        let url = config
            .signer
            .presign_upload(
                &config.bucket,
                &key,
                &signing_time(now)?,
                config.expires,
                size,
            )
            .map_err(|_| Error::Invalid)?;
        if authorize(
            identity,
            services.opa,
            services.roles,
            &id,
            "codebases:write",
        )? != owner
        {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("url".into(), Value::String(url.as_str().into())),
                ("method".into(), Value::String("PUT".into())),
                ("expires_in".into(), Value::from(u64::from(config.expires))),
                (
                    "headers".into(),
                    Value::Object(Object::from([
                        (
                            "Content-Type".into(),
                            Value::String("application/gzip".into()),
                        ),
                        ("Content-Length".into(), Value::String(size.to_string())),
                    ])),
                ),
                ("size_bytes".into(), Value::from(size)),
                ("minio_path".into(), Value::String(key)),
                ("completed".into(), Value::Bool(false)),
            ])),
        )))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(422, "invalid_workspace_upload_request"),
        Err(Error::Forbidden) => failure(403, "workspace_upload_forbidden"),
        Err(Error::Conflict) => failure(404, "workspace_not_found"),
        Err(_) => failure(503, "workspace_upload_unavailable"),
    }
}
