//! Optional operator-owned email delivery binding. Secrets remain in files.
use super::notification_email::Sender;
use crate::json::{self, Value};
use std::net::SocketAddr;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
pub struct Config {
    pub(super) tenant: String,
    pub(super) address: SocketAddr,
    pub(super) from: String,
    pub(super) worker: String,
    pub(super) service_token: PathBuf,
    pub(super) api_key: PathBuf,
    pub(super) interval: Duration,
    pub(super) batch: u32,
}
impl Config {
    pub fn from_environment() -> Result<Option<Self>, String> {
        match std::env::var("CODETETHER_EMAIL_DELIVERY_FILE") {
            Ok(path) => Self::load(Path::new(&path)).map(Some),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(_) => Err("invalid email delivery configuration path".into()),
        }
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let source = crate::forgejo::config::read(path, 16384)
            .map_err(|_| "cannot read email delivery configuration")?;
        Self::parse(&source).map_err(|_| "invalid email delivery configuration".into())
    }
    fn parse(source: &str) -> Result<Self, ()> {
        let Value::Object(root) = json::parse(source).map_err(|_| ())? else {
            return Err(());
        };
        let fields = [
            "tenant_id",
            "address",
            "from_email",
            "worker_name",
            "service_token_file",
            "api_key_file",
            "interval_seconds",
            "batch_size",
        ];
        if root.len() != fields.len() || root.keys().any(|k| !fields.contains(&k.as_str())) {
            return Err(());
        }
        let string = |key| match root.get(key) {
            Some(Value::String(s))
                if !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control) =>
            {
                Ok(s.clone())
            }
            _ => Err(()),
        };
        let number = |key| match root.get(key) {
            Some(Value::Number(n)) => n.as_str().parse::<u32>().map_err(|_| ()),
            _ => Err(()),
        };
        let tenant = string("tenant_id")?;
        let address: SocketAddr = string("address")?.parse().map_err(|_| ())?;
        let from = string("from_email")?;
        let worker = string("worker_name")?;
        let content = crate::notifications::email::Config::new(&from, &worker, None, "task")
            .map_err(|_| ())?;
        Sender::new(address, "validation-only", content).map_err(|_| ())?;
        let service_token = PathBuf::from(string("service_token_file")?);
        let api_key = PathBuf::from(string("api_key_file")?);
        let interval = number("interval_seconds")?;
        let batch = number("batch_size")?;
        if tenant.len() > 1024
            || !service_token.is_absolute()
            || !api_key.is_absolute()
            || !(1..=3600).contains(&interval)
            || !(1..=100).contains(&batch)
        {
            return Err(());
        }
        Ok(Self {
            tenant,
            address,
            from,
            worker,
            service_token,
            api_key,
            interval: Duration::from_secs(u64::from(interval)),
            batch,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const VALID: &str = r#"{"tenant_id":"tenant","address":"127.0.0.1:8080","from_email":"sender@example.test","worker_name":"worker","service_token_file":"/run/service","api_key_file":"/run/key","interval_seconds":30,"batch_size":10}"#;
    #[test]
    fn rejects_invalid_bindings() {
        assert!(Config::parse(VALID).is_ok());
        for (old, new) in [
            ("127.0.0.1:8080", "192.168.1.1:8080"),
            ("127.0.0.1:8080", "127.0.0.1:0"),
            ("sender@example.test", "invalid"),
            ("/run/service", "relative"),
            ("/run/key", "relative"),
            ("\"interval_seconds\":30", "\"interval_seconds\":0"),
            ("\"batch_size\":10", "\"batch_size\":101"),
        ] {
            assert!(
                Config::parse(&VALID.replace(old, new)).is_err(),
                "{old} -> {new}"
            );
        }
        assert!(Config::parse(&VALID.replace("{", "{\"unknown\":true,")).is_err());
        assert!(Config::parse(&VALID.replace("\"tenant_id\":\"tenant\",", "")).is_err());
    }
}
