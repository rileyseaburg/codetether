//! Select the credential verifier without falling back after workload rejection.
use super::{
    conversation_runtime::Authenticate,
    keycloak_auth::{AuthenticatedUser, KeycloakAuthentication, bearer},
    spiffe_auth::{AuthenticatedWorkload, SpiffeAuthentication},
};
use crate::{
    conversations::worker_sync,
    http::Request,
    identity::jwt::UnverifiedToken,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
};
use std::sync::Arc;

pub struct Authentication {
    pub users: Arc<KeycloakAuthentication>,
    pub local: Option<Arc<crate::identity::local_tokens::Tokens>>,
    pub workloads: Option<SpiffeAuthentication>,
}
pub enum Identity {
    User(AuthenticatedUser),
    Local(super::local_login::AuthenticatedLocal),
    ApiKey(super::api_key_auth::AuthenticatedKey),
    Workload(AuthenticatedWorkload),
}
impl Authenticate for Authentication {
    type Identity = Identity;
    fn authentication_status(&self) -> Object { self.users.authentication_status() }

    fn authenticate_login(&self, response: &crate::identity::keycloak_code::Response, client: &str, nonce: &str) -> Result<Self::Identity, AccessError> {
        self.users.authenticate_login(response, client, nonce).map(Identity::User)
    }
    fn authenticate(&self, request: &Request) -> Result<Identity, AccessError> {
        let raw = bearer(request)?;
        if raw.starts_with("ct_") {
            return super::api_key_auth::AuthenticatedKey::authenticate(
                self.users.database.clone(),
                raw,
            )
            .map(Identity::ApiKey);
        }
        if crate::identity::local_tokens::recognizes(raw) {
            let tokens = self.local.as_ref().ok_or(AccessError::Unauthenticated)?;
            return super::local_login::AuthenticatedLocal::authenticate(
                self.users.database.clone(),
                raw,
                tokens,
            )
            .map(Identity::Local);
        }
        // This only routes a credential; it does not authenticate its claims.
        let parsed = match UnverifiedToken::parse(raw) {
            Ok(parsed) => parsed,
            Err(_) => match UnverifiedToken::parse_svid(raw) {
                Ok(parsed) => parsed,
                Err(err) => {
                    eprintln!("auth_reject: jwt_parse={err:?}");
                    return Err(AccessError::Unauthenticated);
                }
            },
        };
        let workload = matches!(parsed.unverified_claims().get("sub"),Some(Value::String(subject)) if subject.get(..9).is_some_and(|prefix|prefix.eq_ignore_ascii_case("spiffe://")));
        if workload {
            self.workloads
                .as_ref()
                .ok_or(AccessError::Unauthenticated)?
                .authenticate(request)
                .map(Identity::Workload)
        } else {
            self.users.authenticate(request).map(Identity::User)
        }
    }
}
impl IdentityVerifier for Identity {
    fn verify(&self) -> Result<Object, AccessError> {
        match self {
            Self::User(user) => user.verify(),
            Self::Local(user) => user.verify(),
            Self::ApiKey(key) => key.verify(),
            Self::Workload(workload) => workload.verify(),
        }
    }
}
impl worker_sync::IdentityVerifier for Identity {
    fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
        match self {
            Self::User(user) => user.verify_worker(),
            Self::ApiKey(_) | Self::Local(_) => Err(worker_sync::Error::Forbidden),
            Self::Workload(workload) => workload.verify_worker(),
        }
    }
    fn verify_worker_stream(&self) -> Result<worker_sync::StreamIdentity, worker_sync::Error> {
        match self {
            Self::User(user) => user.verify_worker_stream(),
            Self::ApiKey(_) | Self::Local(_) => Err(worker_sync::Error::Forbidden),
            Self::Workload(workload) => workload.verify_worker_stream(),
        }
    }
}