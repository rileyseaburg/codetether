//! Deterministic cryptographic identity derivation for autonomous agents.

use ed25519_dalek::VerifyingKey;
use sha2::{Digest, Sha256};
use tether_id_spiffe::{Ed25519Jwk, SpiffeId};

use crate::Error;

/// Canonical cryptographic identity of an agent/worker registered via SCIM 2.0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentCryptoIdentity {
    pub spiffe_id: SpiffeId,
    pub tenant_id: String,
    pub display_name: String,
    pub public_jwk: Ed25519Jwk,
    pub jkt: String,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub active: bool,
}

impl AgentCryptoIdentity {
    /// Build a validated cryptographic agent identity from a SPIFFE ID and Ed25519 verifying key.
    pub fn new(
        spiffe_id: SpiffeId,
        tenant_id: impl Into<String>,
        display_name: impl Into<String>,
        verifying_key: &VerifyingKey,
    ) -> Result<Self, Error> {
        let tenant_id = tenant_id.into();
        let display_name = display_name.into();
        if tenant_id.trim().is_empty() || display_name.trim().is_empty() {
            return Err(Error::InvalidIdentity(
                "tenant_id and display_name must be non-empty".into(),
            ));
        }
        let mut public_jwk = Ed25519Jwk::from_verifying_key(verifying_key, None);
        let jkt = public_jwk.thumbprint_sha256()?;
        public_jwk.kid = Some(jkt.clone());
        Ok(Self {
            spiffe_id,
            tenant_id,
            display_name,
            public_jwk,
            jkt,
            roles: vec!["a2a-agent".to_string()],
            capabilities: Vec::new(),
            active: true,
        })
    }

    /// Replace the default role list.
    pub fn with_roles(mut self, roles: Vec<String>) -> Self {
        self.roles = roles;
        self
    }

    /// Set advertised agent capabilities.
    pub fn with_capabilities(mut self, capabilities: Vec<String>) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Deterministic SCIM `externalId` bound to `(tenant_id, spiffe_id)`.
    pub fn external_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"tether-id:scim:v1:");
        hasher.update(self.tenant_id.as_bytes());
        hasher.update(b":");
        hasher.update(self.spiffe_id.uri().as_bytes());
        let digest = hasher.finalize();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        format!("spiffe-scim:sha256:{hex}")
    }

    /// Deterministic SCIM `userName` safe for IdPs (Keycloak, Okta, Entra).
    pub fn username(&self) -> String {
        let short = &self.external_id()["spiffe-scim:sha256:".len()..][..16];
        format!("agent-{short}")
    }
}
