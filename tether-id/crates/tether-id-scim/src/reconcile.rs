//! Idempotent SCIM 2.0 reconciler and in-memory reference directory.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::json;

use crate::{
    AgentCryptoIdentity, Error, SCIM_AGENT_EXTENSION_SCHEMA, ScimAgentUser, ScimPatchOperation,
    ScimPatchRequest,
};

/// Result of reconciling an agent's cryptographic identity against a SCIM 2.0 server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReconcileOutcome {
    Created(ScimAgentUser),
    Updated(ScimAgentUser),
    Unchanged(ScimAgentUser),
}

/// Transport-agnostic SCIM 2.0 client contract.
pub trait ScimTransport {
    fn find_by_external_id(&self, external_id: &str) -> Result<Option<ScimAgentUser>, Error>;
    fn create_user(&self, user: &ScimAgentUser) -> Result<ScimAgentUser, Error>;
    fn patch_user(&self, id: &str, patch: &ScimPatchRequest) -> Result<ScimAgentUser, Error>;
}

/// Idempotent SCIM 2.0 reconciler for cryptographic agent identities.
pub struct ScimReconciler<'a, T: ScimTransport> {
    transport: &'a T,
}

impl<'a, T: ScimTransport> ScimReconciler<'a, T> {
    pub fn new(transport: &'a T) -> Self {
        Self { transport }
    }

    /// Ensure `identity` is registered in the SCIM directory with its current key, roles, and status.
    pub fn reconcile(&self, identity: &AgentCryptoIdentity) -> Result<ReconcileOutcome, Error> {
        let desired = ScimAgentUser::from_identity(identity);
        let Some(existing) = self.transport.find_by_external_id(&desired.external_id)? else {
            let created = self.transport.create_user(&desired)?;
            return Ok(ReconcileOutcome::Created(created));
        };

        let mut ops = Vec::new();
        if existing.display_name != desired.display_name {
            ops.push(ScimPatchOperation {
                op: "replace".into(),
                path: "displayName".into(),
                value: json!(desired.display_name),
            });
        }
        if existing.active != desired.active {
            ops.push(ScimPatchOperation {
                op: "replace".into(),
                path: "active".into(),
                value: json!(desired.active),
            });
        }
        if existing.agent != desired.agent {
            ops.push(ScimPatchOperation {
                op: "replace".into(),
                path: SCIM_AGENT_EXTENSION_SCHEMA.into(),
                value: serde_json::to_value(&desired.agent)
                    .map_err(|e| Error::Transport(e.to_string()))?,
            });
        }

        if ops.is_empty() {
            return Ok(ReconcileOutcome::Unchanged(existing));
        }

        let id = existing
            .id
            .as_deref()
            .ok_or_else(|| Error::Transport("existing SCIM user missing id".into()))?;
        let updated = self.transport.patch_user(id, &ScimPatchRequest::new(ops))?;
        Ok(ReconcileOutcome::Updated(updated))
    }

    /// Deprovision an agent identity by setting `active = false`.
    pub fn deprovision(&self, external_id: &str) -> Result<Option<ScimAgentUser>, Error> {
        let Some(existing) = self.transport.find_by_external_id(external_id)? else {
            return Ok(None);
        };
        if !existing.active {
            return Ok(Some(existing));
        }
        let id = existing
            .id
            .as_deref()
            .ok_or_else(|| Error::Transport("existing SCIM user missing id".into()))?;
        let patch = ScimPatchRequest::new(vec![ScimPatchOperation {
            op: "replace".into(),
            path: "active".into(),
            value: json!(false),
        }]);
        Ok(Some(self.transport.patch_user(id, &patch)?))
    }
}

/// Thread-safe in-memory SCIM 2.0 directory for unit/integration tests and local development.
#[derive(Default)]
pub struct InMemoryScimDirectory {
    users: Mutex<HashMap<String, ScimAgentUser>>,
    next_id: Mutex<u64>,
}

impl InMemoryScimDirectory {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ScimTransport for InMemoryScimDirectory {
    fn find_by_external_id(&self, external_id: &str) -> Result<Option<ScimAgentUser>, Error> {
        let guard = self
            .users
            .lock()
            .map_err(|_| Error::Transport("directory lock poisoned".into()))?;
        Ok(guard
            .values()
            .find(|u| u.external_id == external_id)
            .cloned())
    }

    fn create_user(&self, user: &ScimAgentUser) -> Result<ScimAgentUser, Error> {
        let mut users = self
            .users
            .lock()
            .map_err(|_| Error::Transport("directory lock poisoned".into()))?;
        if users.values().any(|u| u.external_id == user.external_id) {
            return Err(Error::Conflict(format!(
                "SCIM user already exists for externalId {}",
                user.external_id
            )));
        }
        let mut seq = self
            .next_id
            .lock()
            .map_err(|_| Error::Transport("sequence lock poisoned".into()))?;
        *seq += 1;
        let id = format!("scim-agent-{}", *seq);
        let mut stored = user.clone();
        stored.id = Some(id.clone());
        users.insert(id, stored.clone());
        Ok(stored)
    }

    fn patch_user(&self, id: &str, patch: &ScimPatchRequest) -> Result<ScimAgentUser, Error> {
        let mut users = self
            .users
            .lock()
            .map_err(|_| Error::Transport("directory lock poisoned".into()))?;
        let user = users
            .get_mut(id)
            .ok_or_else(|| Error::NotFound(id.to_string()))?;
        for op in &patch.operations {
            match op.path.as_str() {
                "displayName" => {
                    if let Some(s) = op.value.as_str() {
                        user.display_name = s.to_string();
                    }
                }
                "active" => {
                    if let Some(b) = op.value.as_bool() {
                        user.active = b;
                    }
                }
                SCIM_AGENT_EXTENSION_SCHEMA => {
                    user.agent = serde_json::from_value(op.value.clone())
                        .map_err(|e| Error::Transport(format!("invalid agent patch: {e}")))?;
                }
                other => {
                    return Err(Error::Transport(format!("unsupported patch path: {other}")));
                }
            }
        }
        Ok(user.clone())
    }
}
