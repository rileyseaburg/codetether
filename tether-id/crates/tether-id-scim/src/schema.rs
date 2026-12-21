//! SCIM 2.0 User + Agent cryptographic identity extension models (RFC 7643 / RFC 7644).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tether_id_spiffe::Ed25519Jwk;

use crate::AgentCryptoIdentity;

/// Standard SCIM 2.0 Core User schema URN.
pub const SCIM_USER_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:2.0:User";

/// Custom SCIM 2.0 extension URN carrying SPIFFE + cryptographic key binding.
pub const SCIM_AGENT_EXTENSION_SCHEMA: &str =
    "urn:ietf:params:scim:schemas:extension:tetherid:2.0:Agent";

/// Standard SCIM 2.0 PatchOp schema URN.
pub const SCIM_PATCH_OP_SCHEMA: &str = "urn:ietf:params:scim:api:messages:2.0:PatchOp";

/// Custom SCIM extension payload binding SPIFFE ID and Ed25519 DPoP/assertion key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScimAgentExtension {
    pub spiffe_id: String,
    pub tenant_id: String,
    pub public_key_jwk: Ed25519Jwk,
    pub key_thumbprint: String,
    pub auth_method: String,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// SCIM 2.0 User representation of an autonomous agent workload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScimAgentUser {
    pub schemas: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub external_id: String,
    pub user_name: String,
    pub display_name: String,
    pub active: bool,
    #[serde(rename = "urn:ietf:params:scim:schemas:extension:tetherid:2.0:Agent")]
    pub agent: ScimAgentExtension,
}

impl ScimAgentUser {
    /// Convert an [`AgentCryptoIdentity`] into a SCIM 2.0 User resource.
    pub fn from_identity(identity: &AgentCryptoIdentity) -> Self {
        Self {
            schemas: vec![
                SCIM_USER_SCHEMA.to_string(),
                SCIM_AGENT_EXTENSION_SCHEMA.to_string(),
            ],
            id: None,
            external_id: identity.external_id(),
            user_name: identity.username(),
            display_name: identity.display_name.clone(),
            active: identity.active,
            agent: ScimAgentExtension {
                spiffe_id: identity.spiffe_id.uri().to_string(),
                tenant_id: identity.tenant_id.clone(),
                public_key_jwk: identity.public_jwk.clone(),
                key_thumbprint: identity.jkt.clone(),
                auth_method: "oauth2.1+spiffe+dpop".to_string(),
                roles: identity.roles.clone(),
                capabilities: identity.capabilities.clone(),
            },
        }
    }
}

/// Single RFC 7644 SCIM Patch operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScimPatchOperation {
    pub op: String,
    pub path: String,
    pub value: Value,
}

/// RFC 7644 SCIM PatchOp request envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ScimPatchRequest {
    #[serde(rename = "schemas")]
    pub schemas: Vec<String>,
    pub operations: Vec<ScimPatchOperation>,
}

impl ScimPatchRequest {
    pub fn new(operations: Vec<ScimPatchOperation>) -> Self {
        Self {
            schemas: vec![SCIM_PATCH_OP_SCHEMA.to_string()],
            operations,
        }
    }
}
