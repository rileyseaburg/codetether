//! Load the role names actually shipped in the OPA policy data file.
use super::input::{InvalidContext, RoleConfig};
use crate::json::{self, Value};
use std::{fs::File, io::Read, path::Path};
impl RoleConfig {
    /// No fallback on missing/corrupt policy data: silently replacing custom roles
    /// with built-ins can change authorization. Defaults are explicit config.
    pub fn load(
        path: &Path,
        self_service_default: String,
        keycloak_tenant_default: String,
    ) -> Result<Self, InvalidContext> {
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(|_| InvalidContext)?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| InvalidContext)?;
        if bytes.len() > 1024 * 1024 {
            return Err(InvalidContext);
        }
        let Value::Object(data) =
            json::parse(std::str::from_utf8(&bytes).map_err(|_| InvalidContext)?)
                .map_err(|_| InvalidContext)?
        else {
            return Err(InvalidContext);
        };
        let Some(Value::Object(roles)) = data.get("roles") else {
            return Err(InvalidContext);
        };
        if roles.is_empty()
            || roles
                .iter()
                .any(|(name, role)| name.is_empty() || !matches!(role, Value::Object(_)))
        {
            return Err(InvalidContext);
        }
        let config = Self {
            known_roles: roles.keys().cloned().collect(),
            self_service_default,
            keycloak_tenant_default,
        };
        if !config.known_roles.contains(&config.self_service_default)
            || !config.known_roles.contains(&config.keycloak_tenant_default)
        {
            return Err(InvalidContext);
        }
        Ok(config)
    }
}
