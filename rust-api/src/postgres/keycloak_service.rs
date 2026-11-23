//! Rotatable service credentials for live-authorized background work.
use super::keycloak_auth::KeycloakAuthentication;
use crate::{json::Object, policy::access::IdentityVerifier, protocol::rpc::tasks::AccessError};
use std::{fs::File, io::Read, path::PathBuf, sync::Arc};

/// Pins the authenticated principal and tenant, but never caches its grants.
/// The operator owns the trusted file path and rotates it atomically. No token
/// or claims are logged. This does not fetch or refresh tokens from Keycloak.
pub struct ServiceIdentity {
    authentication: Arc<KeycloakAuthentication>,
    path: PathBuf,
    principal: Object,
}
impl ServiceIdentity {
    pub fn new(
        authentication: Arc<KeycloakAuthentication>,
        path: PathBuf,
    ) -> Result<Self, AccessError> {
        if !path.is_absolute() {
            return Err(AccessError::Unauthenticated);
        }
        let mut identity = Self {
            authentication,
            path,
            principal: Object::new(),
        };
        identity.principal = identity.read()?;
        Ok(identity)
    }
    fn read(&self) -> Result<Object, AccessError> {
        if !std::fs::metadata(&self.path)
            .map_err(|_| AccessError::Unavailable)?
            .is_file()
        {
            return Err(AccessError::Unauthenticated);
        }
        let file = File::open(&self.path).map_err(|_| AccessError::Unavailable)?;
        let metadata = file.metadata().map_err(|_| AccessError::Unavailable)?;
        if !metadata.is_file() || metadata.len() > 65537 {
            return Err(AccessError::Unauthenticated);
        }
        let mut token = String::new();
        file.take(65538)
            .read_to_string(&mut token)
            .map_err(|_| AccessError::Unavailable)?;
        if token.len() > 65537 {
            return Err(AccessError::Unauthenticated);
        }
        // Permit a single conventional terminal newline, not arbitrary whitespace.
        let token = token.strip_suffix('\n').unwrap_or(&token);
        self.authentication.authenticate_token(token)?.verify()
    }
}
impl IdentityVerifier for ServiceIdentity {
    fn verify(&self) -> Result<Object, AccessError> {
        let current = self.read()?;
        for field in ["user_id", "realm_name", "tenant_id"] {
            if current.get(field) != self.principal.get(field) {
                return Err(AccessError::Unauthenticated);
            }
        }
        Ok(current)
    }
}
