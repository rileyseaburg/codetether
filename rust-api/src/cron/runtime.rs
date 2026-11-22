//! Backend selection and tenant namespace resolution; no authorization bypass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    App,
    Knative,
    Disabled,
}
impl Driver {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Knative => "knative",
            Self::Disabled => "disabled",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeError {
    Disabled,
    KnativeUnavailable,
    TenantLookupFailed,
}
#[derive(Clone, Debug)]
pub struct Runtime {
    pub driver: Driver,
    knative_enabled: bool,
    default_namespace: String,
    tenant_namespaces: bool,
    cross_namespace: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Namespace {
    pub name: String,
    /// Allows the caller to report the legacy ignored-override warning.
    pub ignored_cross_namespace: bool,
}
impl Runtime {
    pub fn from_lookup(
        default_namespace: &str,
        knative_enabled: bool,
        mut lookup: impl FnMut(&str) -> Option<String>,
    ) -> Self {
        let mut get = |key, default: &str| {
            lookup(key)
                .map(|s| strip(&s).to_owned())
                .unwrap_or(default.into())
        };
        let driver = match get("CRON_DRIVER", "auto").to_lowercase().as_str() {
            "app" => Driver::App,
            "knative" => Driver::Knative,
            "disabled" => Driver::Disabled,
            _ if knative_enabled => Driver::Knative,
            _ => Driver::App,
        };
        Self {
            driver,
            knative_enabled,
            default_namespace: get("CRON_DEFAULT_NAMESPACE", default_namespace),
            tenant_namespaces: enabled(&get("CRON_TENANT_NAMESPACE_MODE", "false")),
            cross_namespace: enabled(&get("CRON_ALLOW_CROSS_NAMESPACE", "false")),
        }
    }
    /// Adapter availability must come from initialized runtime state, not a
    /// request parameter. Selection alone does not authorize cluster access.
    pub fn active(
        &self,
        strict: bool,
        cluster_adapter_available: bool,
    ) -> Result<Driver, RuntimeError> {
        match self.driver {
            Driver::Disabled if strict => Err(RuntimeError::Disabled),
            Driver::Knative if strict && !(self.knative_enabled && cluster_adapter_available) => {
                Err(RuntimeError::KnativeUnavailable)
            }
            driver => Ok(driver),
        }
    }
    /// Lookup must read the authenticated tenant's configured namespace.
    /// None means tenant or configured namespace absent; errors never fall back.
    pub fn namespace(
        &self,
        tenant: Option<&str>,
        lookup: impl FnOnce(&str) -> Result<Option<String>, RuntimeError>,
    ) -> Result<Namespace, RuntimeError> {
        let mut result = Namespace {
            name: self.default_namespace.clone(),
            ignored_cross_namespace: false,
        };
        if !self.tenant_namespaces {
            return Ok(result);
        }
        let Some(tenant) = tenant.filter(|s| !s.is_empty()) else {
            return Ok(result);
        };
        let Some(namespace) = lookup(tenant)?.filter(|s| !s.is_empty()) else {
            return Ok(result);
        };
        if !self.cross_namespace && namespace != self.default_namespace {
            result.ignored_cross_namespace = true;
        } else {
            result.name = namespace;
        }
        Ok(result)
    }
}
fn enabled(value: &str) -> bool {
    matches!(value.to_lowercase().as_str(), "1" | "true" | "yes" | "on")
}
pub(super) fn strip(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
}
