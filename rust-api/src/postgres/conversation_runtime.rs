//! Request dispatch for native conversation persistence. This does not provide
//! credential verification; deployments must supply a cryptographic verifier.
use super::{conversation_http, conversations::Database, usage};
use crate::{
    conversations::{
        history_http, resume_request, session_details_http, session_listing_http,
        session_sync_http, worker_sync, worker_sync_http,
    },
    http::{Request, Response},
    json::{Object, Value},
    policy::{Opa, access::IdentityVerifier, input::RoleConfig},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};

/// Authenticate the actual HTTP credential once and produce a request-scoped
/// identity. The returned identity's two views must refer to that credential.
/// Request JSON and unsigned claims must never establish this identity.
pub trait Authenticate {
    type Identity: IdentityVerifier + worker_sync::IdentityVerifier;
    fn authenticate(&self, request: &Request) -> Result<Self::Identity, AccessError>;
}

pub struct Runtime<A> {
    pub authentication: A,
    pub database: usage::Config,
    pub opa: Opa,
    pub roles: RoleConfig,
    pub workers: crate::workers::ConnectedRegistry,
    pub routing: crate::routing::Config,
    pub local_bearer: Option<String>,
    pub local_runtime: Option<super::agent_runtime::Runtime>,
}

impl<A: Authenticate> Runtime<A> {
    /// Unrelated routes return None without authentication or database access.
    /// Known routes fail closed on identity or dependency failures.
    pub fn handle(&self, request: &Request, now: &Timestamp) -> Option<Response> {
        let path = request.path();
        let sync =
            worker_sync_http::route(path).is_some() || session_sync_http::route(path).is_some();
        let resume = resume_request::route(path).is_some();
        let read = history_http::route(path).is_some()
            || session_details_http::route(path).is_some()
            || session_listing_http::route(path).is_some();
        if !sync && !resume && !read {
            return None;
        }
        let identity = match self.authentication.authenticate(request) {
            Ok(identity) => identity,
            Err(error) => return Some(failure(error)),
        };
        let connect = || {
            Database::connect(
                &self.database.socket,
                &self.database.user,
                &self.database.database,
                self.database.timeout,
            )
        };
        let reads = match connect() {
            Ok(database) => database,
            Err(_) => return Some(failure(AccessError::Unavailable)),
        };
        if read && !sync && !resume {
            return conversation_http::read(request, &identity, &self.opa, &self.roles, &reads);
        }
        let mut writes = match connect() {
            Ok(database) => database,
            Err(_) => return Some(failure(AccessError::Unavailable)),
        };
        if sync {
            conversation_http::SyncEndpoint {
                identity: &identity,
                worker_identity: &identity,
                opa: &self.opa,
                roles: &self.roles,
                reads: &reads,
                writes: &mut writes,
                usage: &self.database,
            }
            .handle(request, now)
        } else {
            conversation_http::ResumeEndpoint {
                identity: &identity,
                opa: &self.opa,
                roles: &self.roles,
                reads: &reads,
                writes: &mut writes,
                workers: &self.workers,
                routing: &self.routing,
                local_bearer: self.local_bearer.as_deref(),
                local_runtime: self.local_runtime.as_ref(),
            }
            .handle(request, now)
        }
    }
}
fn failure(error: AccessError) -> Response {
    let (status, detail) = match error {
        AccessError::Unauthenticated => (401, "unauthenticated"),
        AccessError::Forbidden => (403, "forbidden"),
        AccessError::Unavailable => (503, "conversation_unavailable"),
    };
    let mut response = Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    );
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
