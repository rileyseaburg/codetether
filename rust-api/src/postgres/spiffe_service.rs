//! Rotatable JWT-SVID file identity for background workers. Every verification
//! reloads the credential, validates its bundle and refreshes database grants.
use super::{conversation_runtime::Authenticate, spiffe_auth::SpiffeAuthentication};
use crate::{
    http::{Header, Request},
    json::Object,
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
};
use std::{fs::File, io::Read, path::PathBuf, sync::Arc};
pub struct ServiceIdentity {
    authentication: Arc<SpiffeAuthentication>,
    path: PathBuf,
    principal: Object,
}
impl ServiceIdentity {
    pub fn new(
        authentication: Arc<SpiffeAuthentication>,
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
        let meta = file.metadata().map_err(|_| AccessError::Unavailable)?;
        if !meta.is_file() || meta.len() > 65537 {
            return Err(AccessError::Unauthenticated);
        }
        let mut token = String::new();
        file.take(65538)
            .read_to_string(&mut token)
            .map_err(|_| AccessError::Unavailable)?;
        if token.len() > 65537 {
            return Err(AccessError::Unauthenticated);
        }
        let token = token.strip_suffix('\n').unwrap_or(&token);
        self.authentication
            .authenticate(&Request {
                method: "GET".into(),
                target: "/internal/workload-identity".into(),
                headers: vec![Header {
                    name: "authorization".into(),
                    value: format!("Bearer {token}").into_bytes(),
                }],
                trailers: vec![],
                body: vec![],
            })?
            .verify()
    }
}
impl IdentityVerifier for ServiceIdentity {
    fn verify(&self) -> Result<Object, AccessError> {
        let current = self.read()?;
        for key in ["user_id", "spiffe_id", "tenant_id", "auth_source"] {
            if current.get(key) != self.principal.get(key) {
                return Err(AccessError::Unauthenticated);
            }
        }
        Ok(current)
    }
}
