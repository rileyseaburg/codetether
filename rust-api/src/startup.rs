//! Executable configuration for the shared application runtime.
use codetether_api::{
    identity::keycloak_verify::TrustedIssuer,
    json::{Object, Value},
    policy::{Opa, input::RoleConfig},
    postgres::{
        conversation_runtime::{McpConfig, Runtime},
        keycloak_auth::KeycloakAuthentication,
        usage::Config,
    },
};
use std::{path::Path, sync::Arc};

pub struct Application {
    issuer: TrustedIssuer,
    roles: RoleConfig,
    opa: Opa,
}
fn required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{name} is required for API startup"))
}
impl Application {
    pub fn load() -> Result<Self, String> {
        let issuer = required("KEYCLOAK_ISSUER")?;
        let realm = required("KEYCLOAK_REALM")?;
        let audiences = required("KEYCLOAK_AUDIENCE")?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let path = required("CODETETHER_JWKS_FILE")?;
        let valid_until = required("CODETETHER_JWKS_VALID_UNTIL")?
            .parse::<i64>()
            .map_err(|_| "invalid CODETETHER_JWKS_VALID_UNTIL")?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "server clock unavailable")?
            .as_secs();
        if valid_until <= 0 || valid_until as u64 <= now {
            return Err("trusted JWKS snapshot has expired".into());
        }
        let issuer =
            TrustedIssuer::from_file(issuer, realm, audiences, Path::new(&path), valid_until)
                .map_err(|_| "invalid or unavailable trusted Keycloak key configuration")?;
        let roles = RoleConfig::load(
            Path::new(&required("CODETETHER_POLICY_DATA_FILE")?),
            "editor".into(),
            "editor".into(),
        )
        .map_err(|_| "invalid or unavailable policy role data")?;
        let address = std::env::var("OPA_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:8181".into())
            .parse()
            .map_err(|_| "invalid OPA_ADDR")?;
        let opa = Opa::new(address).map_err(|_| "OPA_ADDR must be a local address")?;
        Ok(Self { issuer, roles, opa })
    }
    pub fn runtime(self, database: Config) -> Runtime<KeycloakAuthentication> {
        Runtime {
            authentication: KeycloakAuthentication::new(self.issuer, database.clone()),
            database,
            opa: self.opa,
            roles: self.roles,
            loops: Default::default(),
            // No extra lifecycle callbacks are registered. Owned handlers
            // separately deliver committed-task notifications to their workers.
            execution_publisher: Arc::new(|_: &codetether_api::execution::AgentTask| Ok(())),
            mcp: Some(McpConfig {
                discovery: codetether_api::mcp::Discovery {
                    name: "CodeTether".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    capabilities: Object::from([("tools".into(), Value::Object(Object::new()))]),
                    instructions: None,
                },
                allowed_origins: vec![],
            }),
            workers: codetether_api::workers::ConnectedRegistry::new(256, 128)
                .expect("fixed registry limits"),
            routing: Default::default(),
            local_bearer: None,
            local_runtime: None,
        }
    }
}
