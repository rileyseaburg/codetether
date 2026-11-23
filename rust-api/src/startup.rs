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
    cron: Option<(std::path::PathBuf, Vec<String>)>,
}
fn required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{name} is required for API startup"))
}
fn optional(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(format!("invalid {name}")),
    }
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
        let cron = cron_configuration(
            optional("CODETETHER_CRON_WORKSPACES")?,
            optional("CODETETHER_SERVICE_TOKEN_FILE")?,
        )?;
        Ok(Self {
            issuer,
            roles,
            opa,
            cron,
        })
    }
    pub fn runtime(self, database: Config) -> Result<Runtime<Arc<KeycloakAuthentication>>, String> {
        let mut runtime = Runtime {
            authentication: Arc::new(KeycloakAuthentication::new(self.issuer, database.clone())),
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
        };
        if let Some((path, workspaces)) = self.cron {
            let identity = Arc::new(
                codetether_api::postgres::keycloak_service::ServiceIdentity::new(
                    runtime.authentication.clone(),
                    path,
                )
                .map_err(|_| "background service credential verification failed")?,
            );
            for workspace in &workspaces {
                runtime
                    .start_cron_worker(
                        identity.clone(),
                        workspace,
                        codetether_api::postgres::cron_worker::Options {
                            interval: std::time::Duration::from_secs(30),
                            page_size: 100,
                        },
                    )
                    .map_err(|_| "background cron startup failed")?;
            }
            eprintln!(
                "Started {} authorized cron workspace pollers",
                workspaces.len()
            );
        }
        Ok(runtime)
    }
}

fn cron_configuration(
    workspaces: Option<String>,
    token: Option<String>,
) -> Result<Option<(std::path::PathBuf, Vec<String>)>, String> {
    let invalid = || {
        "set CODETETHER_CRON_WORKSPACES and an absolute CODETETHER_SERVICE_TOKEN_FILE together"
            .to_owned()
    };
    match (workspaces, token) {
        (None, None) => Ok(None),
        (Some(workspaces), Some(token)) => {
            let path = std::path::PathBuf::from(token);
            let workspaces: Vec<String> =
                workspaces.split(',').map(|s| s.trim().to_owned()).collect();
            let unique: std::collections::BTreeSet<_> = workspaces.iter().collect();
            if !path.is_absolute()
                || workspaces.len() > 64
                || unique.len() != workspaces.len()
                || workspaces
                    .iter()
                    .any(|s| s.is_empty() || s.len() > 512 || s.chars().any(char::is_control))
            {
                return Err(invalid());
            }
            Ok(Some((path, workspaces)))
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::cron_configuration;
    #[test]
    fn background_configuration_requires_bounded_unique_scope_and_credential() {
        assert!(cron_configuration(None, None).unwrap().is_none());
        for (scope, path) in [
            (None, Some("/token")),
            (Some("a"), None),
            (Some("a"), Some("relative")),
            (Some(""), Some("/token")),
            (Some("a,a"), Some("/token")),
            (Some("a,"), Some("/token")),
        ] {
            assert!(cron_configuration(scope.map(str::to_owned), path.map(str::to_owned)).is_err());
        }
        let (_, scopes) = cron_configuration(Some(" a, b ".into()), Some("/token".into()))
            .unwrap()
            .unwrap();
        assert_eq!(scopes, ["a", "b"]);
    }
}
