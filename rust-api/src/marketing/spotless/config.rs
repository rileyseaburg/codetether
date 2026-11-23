//! Deployment-owned account routing. No default tenant, URL, or credential.
use super::execute::Gateways;
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::Path,
    time::Duration,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Invalid,
}
pub struct Binding {
    account: String,
    gateways: Gateways,
}
impl Binding {
    pub fn account(&self) -> &str {
        &self.account
    }
    pub fn gateways(&self) -> &Gateways {
        &self.gateways
    }
}
pub struct Config {
    bindings: BTreeMap<String, Binding>,
}
impl Config {
    /// Credential files are read once and never included in diagnostics.
    pub fn load(path: &Path) -> Result<Self, Error> {
        let raw = crate::forgejo::config::read(path, 128 * 1024).map_err(|_| Error::Unavailable)?;
        Self::parse(&raw, |path| {
            crate::forgejo::config::read(path, 4096).map_err(|_| Error::Unavailable)
        })
    }
    /// The caller must obtain this tenant from a verified identity, not arguments.
    pub fn for_tenant(&self, tenant: &str) -> Option<&Binding> {
        self.bindings.get(tenant)
    }
    fn parse(
        raw: &str,
        mut credential: impl FnMut(&Path) -> Result<String, Error>,
    ) -> Result<Self, Error> {
        let Value::Object(root) = json::parse(raw).map_err(|_| Error::Invalid)? else {
            return Err(Error::Invalid);
        };
        if root.len() != 1 {
            return Err(Error::Invalid);
        }
        let Some(Value::Array(rows)) = root.get("bindings") else {
            return Err(Error::Invalid);
        };
        if rows.is_empty() || rows.len() > 128 {
            return Err(Error::Invalid);
        }
        let mut bindings = BTreeMap::new();
        let mut accounts = BTreeSet::new();
        for row in rows {
            let Value::Object(row) = row else {
                return Err(Error::Invalid);
            };
            if row.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "tenant_id"
                        | "account_id"
                        | "orpc_address"
                        | "rust_address"
                        | "orpc_bearer_file"
                        | "rust_bearer_file"
                        | "timeout_seconds"
                )
            }) {
                return Err(Error::Invalid);
            }
            let tenant = text(row, "tenant_id")?;
            let account = text(row, "account_id")?;
            if tenant.len() > 256 || account.len() > 256 || bindings.contains_key(tenant) {
                return Err(Error::Invalid);
            }
            let timeout = match row.get("timeout_seconds") {
                None => 30,
                Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?,
                _ => return Err(Error::Invalid),
            };
            if !(1..=120).contains(&timeout) {
                return Err(Error::Invalid);
            }
            let address = |key| -> Result<SocketAddr, Error> {
                let a: SocketAddr = text(row, key)?.parse().map_err(|_| Error::Invalid)?;
                if !a.ip().is_loopback() || a.port() == 0 {
                    return Err(Error::Invalid);
                }
                Ok(a)
            };
            let orpc_address = address("orpc_address")?;
            let rust_address = address("rust_address")?;
            if !accounts.insert((orpc_address, rust_address, account.to_owned())) {
                return Err(Error::Invalid);
            }
            let mut client = |address, key| -> Result<LocalClient, Error> {
                let path = Path::new(text(row, key)?);
                if !path.is_absolute() {
                    return Err(Error::Invalid);
                }
                let token = credential(path)?;
                let token = token.trim();
                if token.is_empty()
                    || token.len() > 4096
                    || !token.bytes().all(|b| (33..=126).contains(&b))
                {
                    return Err(Error::Invalid);
                }
                LocalClient::new(address, Duration::from_secs(timeout))
                    .and_then(|c| c.with_bearer(token))
                    .map_err(|_| Error::Invalid)
            };
            let gateways = Gateways {
                orpc: client(orpc_address, "orpc_bearer_file")?,
                rust: client(rust_address, "rust_bearer_file")?,
            };
            bindings.insert(
                tenant.into(),
                Binding {
                    account: account.into(),
                    gateways,
                },
            );
        }
        Ok(Self { bindings })
    }
}
fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(s)) if !s.is_empty() && !s.chars().any(char::is_control) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const ROW: &str = r#"{"tenant_id":"t1","account_id":"account-one","orpc_address":"127.0.0.1:8081","rust_address":"127.0.0.1:8080","orpc_bearer_file":"/run/secrets/orpc","rust_bearer_file":"/run/secrets/rust"}"#;
    fn parse(raw: &str) -> Result<Config, Error> {
        Config::parse(raw, |_| Ok("synthetic-token\n".into()))
    }
    #[test]
    fn account_configuration_has_no_tenant_fallback() {
        let c = parse(&format!(r#"{{"bindings":[{ROW}]}}"#)).unwrap();
        assert_eq!(c.for_tenant("t1").unwrap().account(), "account-one");
        assert!(c.for_tenant("t2").is_none());
        assert!(c.for_tenant("").is_none());
        assert!(parse(&format!(r#"{{"bindings":[{ROW},{ROW}]}}"#)).is_err());
        let other = ROW.replace("t1", "t2");
        assert!(parse(&format!(r#"{{"bindings":[{ROW},{other}]}}"#)).is_err());
    }
    #[test]
    fn account_configuration_rejects_unsafe_destinations_and_credentials() {
        let raw = format!(r#"{{"bindings":[{ROW}]}}"#);
        for (from, to) in [
            ("127.0.0.1:8081", "192.168.1.2:8081"),
            ("127.0.0.1:8081", "127.0.0.1:0"),
            ("/run/secrets/orpc", "relative"),
            ("account-one", ""),
        ] {
            assert!(parse(&raw.replace(from, to)).is_err());
        }
        for token in ["", "secret\r\nInjected: value", "has space"] {
            assert!(Config::parse(&raw, |_| Ok(token.into())).is_err());
        }
        assert!(Config::parse(&raw, |_| Err(Error::Unavailable)).is_err());
    }
}
