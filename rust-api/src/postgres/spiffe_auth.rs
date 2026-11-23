//! Workload authentication through trusted JWT-SVIDs and durable authority bindings.
use super::{
    Transaction, conversation_runtime::Authenticate, keycloak_auth::bearer, usage::Config,
};
use crate::{
    conversations::worker_sync,
    http::Request,
    identity::spiffe::{self, TrustedBundle},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

enum Bundle {
    Snapshot(TrustedBundle),
    File(crate::identity::spiffe_bundle_file::BundleFile),
}
impl Bundle {
    fn verify(&self, token: &str, now: i64) -> Result<spiffe::VerifiedSvid, spiffe::Error> {
        match self {
            Self::Snapshot(bundle) => bundle.verify(token, now),
            Self::File(bundle) => bundle.verify(token, now),
        }
    }
}
pub struct SpiffeAuthentication {
    bundle: Bundle,
    database: Config,
}
/// Request-scoped authority. No fields can be supplied by an HTTP caller.
pub struct AuthenticatedWorkload {
    context: Object,
    worker: Option<String>,
    tenant: String,
    expires_at: SystemTime,
}
impl IdentityVerifier for AuthenticatedWorkload {
    fn verify(&self) -> Result<Object, AccessError> {
        if SystemTime::now() >= self.expires_at {
            return Err(AccessError::Unauthenticated);
        }
        Ok(self.context.clone())
    }
}
impl worker_sync::IdentityVerifier for AuthenticatedWorkload {
    fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
        if SystemTime::now() >= self.expires_at {
            return Err(worker_sync::Error::Unauthenticated);
        }
        Ok(worker_sync::WorkerIdentity {
            id: self.worker.clone().ok_or(worker_sync::Error::Forbidden)?,
            tenant: self.tenant.clone(),
        })
    }
    fn verify_worker_stream(&self) -> Result<worker_sync::StreamIdentity, worker_sync::Error> {
        Ok(worker_sync::StreamIdentity {
            worker: self.verify_worker()?,
            expires_at: self.expires_at,
        })
    }
}
impl SpiffeAuthentication {
    pub fn new(bundle: TrustedBundle, database: Config) -> Self {
        Self {
            bundle: Bundle::Snapshot(bundle),
            database,
        }
    }
    pub fn from_file(
        bundle: crate::identity::spiffe_bundle_file::BundleFile,
        database: Config,
    ) -> Self {
        Self {
            bundle: Bundle::File(bundle),
            database,
        }
    }
}
impl Authenticate for SpiffeAuthentication {
    type Identity = AuthenticatedWorkload;
    fn authenticate(&self, request: &Request) -> Result<Self::Identity, AccessError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| AccessError::Unavailable)?
            .as_secs();
        let now = i64::try_from(now).map_err(|_| AccessError::Unavailable)?;
        let svid = self
            .bundle
            .verify(bearer(request)?, now)
            .map_err(|e| match e {
                spiffe::Error::Configuration
                | spiffe::Error::ExpiredBundle
                | spiffe::Error::BundleUnavailable => AccessError::Unavailable,
                _ => AccessError::Unauthenticated,
            })?;
        let deadline =
            u64::try_from(svid.valid_until()).map_err(|_| AccessError::Unauthenticated)?;
        let expires_at = UNIX_EPOCH
            .checked_add(Duration::from_secs(deadline))
            .ok_or(AccessError::Unauthenticated)?;
        let spiffe = svid.id().uri();
        let mut connection = self
            .database
            .connect()
            .map_err(|_| AccessError::Unavailable)?;
        let result=connection.query(
            "SELECT jsonb_build_object('tenant_id',b.tenant_id,'roles',b.roles,'keycloak_sub',b.keycloak_subject,'realm_name',b.keycloak_realm,'persona_id',b.persona_id,'provenance_id',b.provenance_id,'worker_id',w.worker_id) AS identity FROM agent_identity_bindings b JOIN tenants t ON t.id=b.tenant_id AND t.realm_name=b.keycloak_realm LEFT JOIN workers w ON w.spiffe_id=b.spiffe_id AND w.tenant_id=b.tenant_id AND w.status='active' WHERE b.spiffe_id=$1 LIMIT 2",
            &[Some(&spiffe)],
        ).map_err(|_|AccessError::Unavailable)?;
        if result.transaction != Transaction::Idle
            || result.columns != ["identity"]
            || result.rows.len() > 1
            || !result.command.starts_with("SELECT ")
        {
            return Err(AccessError::Unavailable);
        }
        let row = result.rows.first().ok_or(AccessError::Forbidden)?;
        let [Some(encoded)] = row.as_slice() else {
            return Err(AccessError::Unavailable);
        };
        if encoded.len() > 1024 * 1024 {
            return Err(AccessError::Unavailable);
        }
        let Value::Object(stored) = json::parse(encoded).map_err(|_| AccessError::Unavailable)?
        else {
            return Err(AccessError::Unavailable);
        };
        let tenant = field(&stored, "tenant_id", 512)?.to_owned();
        let worker = match stored.get("worker_id") {
            Some(Value::Null) => None,
            _ => Some(field(&stored, "worker_id", 512)?.to_owned()),
        };
        let Some(Value::Array(roles)) = stored.get("roles") else {
            return Err(AccessError::Unavailable);
        };
        if roles.len() > 128
            || !roles
                .iter()
                .all(|r| matches!(r,Value::String(s) if valid(s,256)))
        {
            return Err(AccessError::Unavailable);
        }
        let mut context = Object::from([
            ("user_id".into(), Value::String(spiffe.clone())),
            ("sub".into(), Value::String(spiffe.clone())),
            ("spiffe_id".into(), Value::String(spiffe)),
            ("auth_source".into(), Value::String("spiffe".into())),
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("roles".into(), Value::Array(roles.clone())),
            ("scopes".into(), Value::Array(vec![])),
        ]);
        for name in ["keycloak_sub", "realm_name", "persona_id", "provenance_id"] {
            context.insert(
                name.into(),
                Value::String(field(&stored, name, 1024)?.into()),
            );
        }
        Ok(AuthenticatedWorkload {
            context,
            worker,
            tenant,
            expires_at,
        })
    }
}
fn valid(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}
fn field<'a>(object: &'a Object, name: &str, limit: usize) -> Result<&'a str, AccessError> {
    match object.get(name) {
        Some(Value::String(value)) if valid(value, limit) => Ok(value),
        _ => Err(AccessError::Unavailable),
    }
}
