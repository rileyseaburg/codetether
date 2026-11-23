//! Authenticated workspace sync acknowledgment based on observed object metadata.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    workspace_download::{Config, authorize, signing_time},
};
use crate::{
    http::{Request, Response, client::object_head::Gateway},
    json::{self, Object, Value},
    object_storage::Method,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::path::Path;

pub fn gateway_from_env() -> Option<Gateway> {
    let file = std::env::var_os("CODETETHER_OBJECT_GATEWAY_FILE")?;
    let raw = crate::forgejo::config::read(Path::new(&file), 8192).ok()?;
    let Value::Object(o) = json::parse(&raw).ok()? else {
        return None;
    };
    if o.len() != 3
        || o.keys()
            .any(|k| !["address", "origin", "token_file"].contains(&k.as_str()))
    {
        return None;
    }
    let token_path = text(&o, "token_file").ok()??;
    if !Path::new(token_path).is_absolute() {
        return None;
    }
    let token = crate::forgejo::config::read(Path::new(token_path), 8192).ok()?;
    Gateway::new(
        text(&o, "address").ok()??.parse().ok()?,
        text(&o, "origin").ok()??,
        token.trim_end_matches(['\r', '\n']),
    )
    .ok()
}
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/workspaces/")?
            .strip_suffix("/sync")?,
    )
}
fn input(r: &Request) -> Result<(u64, u64, String), Error> {
    if r.target.contains('?') || r.body.len() > 4096 {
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
    if o.keys()
        .any(|k| !["size_bytes", "files_changed", "etag"].contains(&k.as_str()))
    {
        return Err(Error::Invalid);
    }
    let number = |key| match o.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Invalid),
        _ => Err(Error::Invalid),
    };
    let size = number("size_bytes")?;
    if size == 0 || size > 500 * 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let files = if o.contains_key("files_changed") {
        number("files_changed")?
    } else {
        0
    };
    let etag = text(&o, "etag")?.ok_or(Error::Invalid)?;
    if etag.len() < 3
        || etag.len() > 1024
        || !etag.starts_with('"')
        || !etag.ends_with('"')
        || !etag[1..etag.len() - 1]
            .bytes()
            .all(|b| (33..=126).contains(&b) && b != b'"')
    {
        return Err(Error::Invalid);
    }
    Ok((size, files, etag.into()))
}
pub fn handle(
    r: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    config: Option<&Config>,
    gateway: Option<&Gateway>,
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
        let (size, files, etag) = input(r)?;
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
        let row=one(&mut c,"SELECT jsonb_build_object('minio_path',w.minio_path) FROM workspaces w WHERE w.id=$1 AND w.tenant_id=$2 AND w.status IS DISTINCT FROM 'pending_registration' FOR UPDATE",&[Some(&id),Some(&owner.0)])?.ok_or(Error::Conflict)?;
        let key = format!("workspaces/{id}.tar.gz");
        if text(&row, "minio_path")?.is_some_and(|stored| stored != key) {
            return Ok(failure(409, "workspace_object_requires_explicit_migration"));
        }
        let config = config.ok_or(Error::Unavailable)?;
        let url = config
            .signer
            .presign(
                Method::Head,
                Some(&config.bucket),
                &key,
                &signing_time(now)?,
                30,
            )
            .map_err(|_| Error::Invalid)?;
        let metadata = gateway
            .ok_or(Error::Unavailable)?
            .head(&url)
            .map_err(|_| Error::Unavailable)?;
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
        if metadata.status != 200
            || metadata.content_length != Some(size)
            || metadata.etag.as_deref() != Some(&etag)
        {
            return Ok(failure(409, "workspace_object_not_verified"));
        }
        let updated=one(&mut c,"WITH changed AS (UPDATE workspaces SET minio_path=$3,last_sync_at=clock_timestamp(),updated_at=clock_timestamp() WHERE id=$1 AND tenant_id=$2 RETURNING last_sync_at) SELECT jsonb_build_object('synced_at',last_sync_at) FROM changed",&[Some(&id),Some(&owner.0),Some(&key)])?.ok_or(Error::Conflict)?;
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
                ("acknowledged".into(), Value::Bool(true)),
                ("workspace_id".into(), Value::String(id)),
                ("minio_path".into(), Value::String(key)),
                ("size_bytes".into(), Value::from(size)),
                ("files_changed".into(), Value::from(files)),
                ("etag".into(), Value::String(etag)),
                (
                    "synced_at".into(),
                    updated
                        .get("synced_at")
                        .cloned()
                        .ok_or(Error::Unavailable)?,
                ),
            ])),
        )))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(422, "invalid_workspace_sync_request"),
        Err(Error::Forbidden) => failure(403, "workspace_sync_forbidden"),
        Err(Error::Conflict) => failure(404, "workspace_not_found"),
        Err(_) => failure(503, "workspace_sync_outcome_unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sync_requires_bounded_size_and_a_strong_etag() {
        let mut r = Request {
            method: "POST".into(),
            target: "/v1/agent/workspaces/w/sync".into(),
            headers: vec![crate::http::Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            }],
            trailers: vec![],
            body: vec![],
        };
        for invalid in [
            r#"{"size_bytes":0,"etag":"\"a\""}"#,
            r#"{"size_bytes":524288001,"etag":"\"a\""}"#,
            r#"{"size_bytes":-1,"etag":"\"a\""}"#,
            r#"{"size_bytes":1.5,"etag":"\"a\""}"#,
            r#"{"size_bytes":1,"etag":"W/\"a\""}"#,
            r#"{"size_bytes":1,"etag":"\"\""}"#,
            r#"{"size_bytes":1,"etag":"\"a\"","worker_id":"foreign"}"#,
        ] {
            r.body = invalid.as_bytes().to_vec();
            assert!(input(&r).is_err(), "{invalid}");
        }
        r.body = br#"{"size_bytes":524288000,"etag":"\"abc-2\""}"#.to_vec();
        assert_eq!(input(&r).unwrap(), (524288000, 0, "\"abc-2\"".into()));
        r.target.push_str("?tenant_id=other");
        assert!(input(&r).is_err());
    }
}
