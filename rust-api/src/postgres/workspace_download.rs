//! Tenant-authorized direct object download; the API never buffers tarballs.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    object_storage::{Method, Signer},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
    timestamp::Timestamp,
};
use std::path::Path;
pub struct Config {
    pub(crate) signer: Signer,
    pub(crate) bucket: String,
    pub(crate) expires: u32,
}
impl Config {
    pub fn new(signer: Signer, bucket: String, expires: u32) -> Option<Self> {
        if !(1..=3600).contains(&expires) {
            return None;
        }
        signer
            .presign(
                Method::Get,
                Some(&bucket),
                "validation",
                "20000101T000000Z",
                expires,
            )
            .ok()?;
        Some(Self {
            signer,
            bucket,
            expires,
        })
    }
    pub fn from_env() -> Option<Self> {
        let file = std::env::var_os("CODETETHER_OBJECT_STORAGE_FILE")?;
        let raw = crate::forgejo::config::read(Path::new(&file), 16384).ok()?;
        Self::parse(&raw, |p| crate::forgejo::config::read(p, 8192).ok())
    }
    fn parse(raw: &str, mut read: impl FnMut(&Path) -> Option<String>) -> Option<Self> {
        let Value::Object(o) = json::parse(raw).ok()? else {
            return None;
        };
        if o.keys().any(|k| {
            ![
                "origin",
                "region",
                "bucket",
                "expires_seconds",
                "access_key_file",
                "secret_key_file",
                "session_token_file",
            ]
            .contains(&k.as_str())
        }) {
            return None;
        }
        let string = |key| match o.get(key) {
            Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
            _ => None,
        };
        let expires = match o.get("expires_seconds") {
            Some(Value::Number(n)) => n.as_str().parse().ok()?,
            _ => return None,
        };
        let mut secret = |key| {
            let p = Path::new(string(key)?);
            if !p.is_absolute() {
                return None;
            }
            Some(read(p)?.trim_end_matches(['\r', '\n']).to_owned())
        };
        let access = secret("access_key_file")?;
        let key = secret("secret_key_file")?;
        let token = if o.contains_key("session_token_file") {
            Some(secret("session_token_file")?)
        } else {
            None
        };
        let signer = Signer::new(
            string("origin")?,
            string("region")?,
            &access,
            &key,
            token.as_deref(),
        )
        .ok()?;
        Self::new(signer, string("bucket")?.into(), expires)
    }
}
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/workspaces/")?
            .strip_suffix("/download")?,
    )
}
pub(crate) fn authorize(
    identity: &impl IdentityVerifier,
    opa: &Opa,
    roles: &RoleConfig,
    id: &str,
    permission: &str,
) -> Result<(String, String), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let tenant = text(&user, "tenant_id")?
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .ok_or(Error::Forbidden)?;
    let uid = text(&user, "user_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let input = build_input(
        &user,
        permission,
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.into())),
            ("id".into(), Value::String(id.into())),
            ("type".into(), Value::String("workspace".into())),
        ]),
        roles,
    )
    .map_err(|_| Error::Forbidden)?;
    if !opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::Forbidden);
    }
    Ok((tenant.into(), uid.into()))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    config: Option<&Config>,
    now: &Timestamp,
) -> Response {
    let result = (|| -> Result<Response, Error> {
        let id = route(request.path()).ok_or(Error::Invalid)?;
        let owner = authorize(
            identity,
            services.opa,
            services.roles,
            &id,
            "codebases:read",
        )?;
        if request.method != "GET" {
            return Ok(failure(405, "method_not_allowed"));
        }
        if !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let stream = match request.target.split_once('?').map(|(_, q)| q) {
            None | Some("stream=false") => false,
            Some("stream=true") => true,
            _ => return Err(Error::Invalid),
        };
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
        if stream {
            if authorize(
                identity,
                services.opa,
                services.roles,
                &id,
                "codebases:read",
            )? != owner
            {
                return Err(Error::Forbidden);
            }
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            return Ok(failure(410, "use_direct_workspace_download_url"));
        }
        let config = config.ok_or(Error::Unavailable)?;
        let expected = format!("workspaces/{id}.tar.gz");
        let key = text(&row, "minio_path")?.unwrap_or(&expected);
        if key != expected {
            return Ok(failure(409, "workspace_object_requires_explicit_migration"));
        }
        let stamp = signing_time(now)?;
        let url = config
            .signer
            .presign(
                Method::Get,
                Some(&config.bucket),
                key,
                &stamp,
                config.expires,
            )
            .map_err(|_| Error::Invalid)?;
        if authorize(
            identity,
            services.opa,
            services.roles,
            &id,
            "codebases:read",
        )? != owner
        {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("url".into(), Value::String(url.as_str().into())),
                ("expires_in".into(), Value::from(u64::from(config.expires))),
                ("minio_path".into(), Value::String(key.into())),
                ("object_existence_verified".into(), Value::Bool(false)),
            ])),
        )))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(422, "invalid_workspace_download_request"),
        Err(Error::Conflict) => failure(404, "workspace_not_found"),
        Err(Error::Forbidden) => failure(403, "workspace_download_forbidden"),
        Err(_) => failure(503, "workspace_download_unavailable"),
    }
}
pub(crate) fn signing_time(now: &Timestamp) -> Result<String, Error> {
    let epoch = Timestamp::from_value(&Value::String("1970-01-01T00:00:00Z".into()))
        .map_err(|_| Error::Invalid)?;
    let seconds = now.elapsed_utc_micros(&epoch).div_euclid(1_000_000);
    let utc = Timestamp::from_epoch_seconds(seconds as f64).map_err(|_| Error::Invalid)?;
    let [y, m, d, h, min, s] = utc.calendar_parts();
    Ok(format!("{y:04}{m:02}{d:02}T{h:02}{min:02}{s:02}Z"))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configuration_requires_bounded_lifetimes_and_explicit_files() {
        let raw = r#"{"origin":"https://storage.test","region":"us-east-1","bucket":"bucket","expires_seconds":300,"access_key_file":"/access","secret_key_file":"/secret"}"#;
        assert!(Config::parse(raw, |_| Some("fixture\n".into())).is_some());
        assert!(Config::parse(&raw.replace("300", "3601"), |_| Some("fixture".into())).is_none());
        assert!(Config::parse(&raw.replace("/access", "access"), |_| panic!()).is_none());
        assert!(
            Config::parse(&raw.replace("https://", "http://"), |_| Some(
                "fixture".into()
            ))
            .is_none()
        );
    }
}
