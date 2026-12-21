//! Automatic SCIM 2.0 provisioning and reconciliation for cryptographic agent identities.

pub mod identity;
pub mod reconcile;
pub mod schema;

pub use identity::AgentCryptoIdentity;
pub use reconcile::{InMemoryScimDirectory, ReconcileOutcome, ScimReconciler, ScimTransport};
pub use schema::{
    SCIM_AGENT_EXTENSION_SCHEMA, SCIM_PATCH_OP_SCHEMA, SCIM_USER_SCHEMA, ScimAgentExtension,
    ScimAgentUser, ScimPatchOperation, ScimPatchRequest,
};

use thiserror::Error;

/// Errors produced by `tether-id-scim`.
#[derive(Debug, Error)]
pub enum Error {
    #[error("SPIFFE error: {0}")]
    Spiffe(#[from] tether_id_spiffe::Error),
    #[error("invalid agent identity: {0}")]
    InvalidIdentity(String),
    #[error("SCIM conflict: {0}")]
    Conflict(String),
    #[error("SCIM resource not found: {0}")]
    NotFound(String),
    #[error("SCIM transport error: {0}")]
    Transport(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use tether_id_spiffe::SpiffeId;

    #[test]
    fn scim_reconciler_creates_converges_rotates_and_deprovisions() {
        let dir = InMemoryScimDirectory::new();
        let reconciler = ScimReconciler::new(&dir);
        let spiffe_id = SpiffeId::k8s_service_account("codetether.io", "dev", "worker-1").unwrap();

        let key1 = SigningKey::from_bytes(&[1u8; 32]);
        let id1 = AgentCryptoIdentity::new(spiffe_id.clone(), "tenant-a", "Worker 1", &key1.verifying_key())
            .unwrap()
            .with_capabilities(vec!["tasks:execute".into()]);

        // 1. Initial registration creates the SCIM user.
        let created = match reconciler.reconcile(&id1).unwrap() {
            ReconcileOutcome::Created(u) => u,
            other => panic!("expected Created, got {other:?}"),
        };
        assert!(created.active);
        assert_eq!(created.agent.key_thumbprint, id1.jkt);

        // 2. Re-running with identical state is an idempotent no-op.
        assert!(matches!(
            reconciler.reconcile(&id1).unwrap(),
            ReconcileOutcome::Unchanged(_)
        ));

        // 3. Rotating the agent's Ed25519 key patches the SCIM extension in place.
        let key2 = SigningKey::from_bytes(&[2u8; 32]);
        let id2 = AgentCryptoIdentity::new(spiffe_id, "tenant-a", "Worker 1", &key2.verifying_key())
            .unwrap()
            .with_capabilities(vec!["tasks:execute".into()]);
        let updated = match reconciler.reconcile(&id2).unwrap() {
            ReconcileOutcome::Updated(u) => u,
            other => panic!("expected Updated, got {other:?}"),
        };
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.agent.key_thumbprint, id2.jkt);

        // 4. Deprovisioning flips active -> false.
        let disabled = reconciler.deprovision(&id2.external_id()).unwrap().unwrap();
        assert!(!disabled.active);
    }
}
