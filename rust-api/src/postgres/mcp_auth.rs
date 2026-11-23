//! Additional audience binding for OAuth credentials presented to MCP.
use super::{conversation_runtime::Authenticate, keycloak_auth::bearer};
use crate::{
    http::Request, identity::jwt::UnverifiedToken, json::Value, mcp::authorization::Config,
    policy::access::IdentityVerifier, protocol::rpc::tasks::AccessError,
};
/// Authenticate first, then bind verified Keycloak credentials to this resource.
/// API keys, local first-party credentials and SPIFFE identities retain their
/// separate verification and policy rules; they are not advertised OAuth grants.
pub fn authenticate<A: Authenticate>(
    authentication: &A,
    request: &Request,
    resource: Option<&Config>,
) -> Result<A::Identity, AccessError> {
    let identity = authentication.authenticate(request)?;
    let user = identity.verify()?;
    if user.get("auth_source") == Some(&Value::String("keycloak".into())) {
        let resource = resource.ok_or(AccessError::Unavailable)?;
        // Authentication above established the signature and standard claims.
        // Parsing here cannot authenticate a token on its own.
        let token =
            UnverifiedToken::parse(bearer(request)?).map_err(|_| AccessError::Unauthenticated)?;
        if !resource.accepts_claims(token.unverified_claims()) {
            return Err(AccessError::Unauthenticated);
        }
    }
    Ok(identity)
}
