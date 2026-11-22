//! MCP execution tools backed by native PostgreSQL. The supplied endpoint must
//! carry the verifier for this request, not client-provided identity fields.
use super::{execution::Database, usage::Config};
use crate::{
    execution::store::{PublicationStatus, Publisher, Store},
    http::{Request, Response},
    json::Object,
    mcp::{
        dispatch::{Endpoint, HandlerError},
        task_tools::TaskTools,
    },
    policy::access::{IdentityVerifier, PolicyAccess},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};

struct Verified<'a>(&'a Object);
impl IdentityVerifier for Verified<'_> {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}

/// Protocol, origin, credential and MCP permission checks happen before the
/// factory opens PostgreSQL. Resource checks and reads use the same store.
/// Discovery requires no database connection. Failed notifications never retry
/// a committed cancellation and are exposed separately from its result.
pub fn handle<I: IdentityVerifier, P: Publisher>(
    endpoint: &Endpoint<'_, I>,
    request: &Request,
    config: &Config,
    publisher: P,
    now: &Timestamp,
) -> Response {
    let mut publication = PublicationStatus::default();
    let mut response = endpoint.handle(request, |call, user| {
        let identity = Verified(user);
        let Some(crate::json::Value::String(tenant)) = user.get("tenant_id") else {
            return Err(HandlerError::Forbidden);
        };
        let database = Database::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| HandlerError::Unavailable)?;
        let store =
            Store::new(database, tenant, publisher).map_err(|_| HandlerError::Unavailable)?;
        let access = PolicyAccess {
            opa: endpoint.opa,
            identity: &identity,
            resources: &store,
            roles: endpoint.roles,
        };
        let result = TaskTools {
            tasks: &store,
            access: &access,
            now,
        }
        .invoke(call);
        publication = store.publication_status();
        result
    });
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    if publication.failed > 0 {
        response.headers.push((
            "X-CodeTether-Publication-Errors".into(),
            publication.failed.to_string(),
        ));
    }
    response
}
