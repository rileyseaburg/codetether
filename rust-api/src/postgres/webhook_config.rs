//! Optional operator-owned webhook delivery binding. Secrets remain in files.
use super::notification_webhook::Webhook;
use crate::json::{self, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
pub struct Config {
    pub(super) tenant: String,
    pub(super) destination: String,
    pub(super) service_token: PathBuf,
    pub(super) signing_secret: PathBuf,
    pub(super) interval: Duration,
    pub(super) batch: u32,
}
impl Config {
    pub fn from_environment() -> Result<Option<Self>, String> {
        match std::env::var("CODETETHER_WEBHOOK_DELIVERY_FILE") {
            Ok(path) => Self::load(Path::new(&path)).map(Some),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(_) => Err("invalid webhook delivery configuration path".into()),
        }
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let source = crate::forgejo::config::read(path, 16384)
            .map_err(|_| "cannot read webhook delivery configuration")?;
        Self::parse(&source).map_err(|_| "invalid webhook delivery configuration".into())
    }
    fn parse(source: &str) -> Result<Self, ()> {
        let Value::Object(root) = json::parse(source).map_err(|_| ())? else {
            return Err(());
        };
        let fields = [
            "tenant_id",
            "destination",
            "service_token_file",
            "signing_secret_file",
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
        let destination = string("destination")?;
        Webhook::new(&destination, b"validation-only").map_err(|_| ())?;
        let service_token = PathBuf::from(string("service_token_file")?);
        let signing_secret = PathBuf::from(string("signing_secret_file")?);
        let interval = number("interval_seconds")?;
        let batch = number("batch_size")?;
        if tenant.len() > 1024
            || !service_token.is_absolute()
            || !signing_secret.is_absolute()
            || !(1..=3600).contains(&interval)
            || !(1..=100).contains(&batch)
        {
            return Err(());
        }
        Ok(Self {
            tenant,
            destination,
            service_token,
            signing_secret,
            interval: Duration::from_secs(u64::from(interval)),
            batch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const VALID: &str = r#"{"tenant_id":"t","destination":"http://127.0.0.1:1234/hook","service_token_file":"/run/service","signing_secret_file":"/run/secret","interval_seconds":1,"batch_size":10}"#;
    #[test]
    fn operator_configuration_is_strict_and_bounded() {
        assert!(Config::parse(VALID).is_ok());
        for invalid in [
            VALID.replace("127.0.0.1", "192.0.2.1"),
            VALID.replace("http://", "https://"),
            VALID.replace("/run/service", "relative"),
            VALID.replace("/run/secret", "relative"),
            VALID.replace("\"batch_size\":10", "\"batch_size\":101"),
            VALID.replace("\"interval_seconds\":1", "\"interval_seconds\":0"),
            VALID.replace("\"tenant_id\":\"t\"", "\"tenant_id\":\"\""),
            VALID.replace("\"batch_size\":10", "\"batch_size\":10,\"extra\":true"),
        ] {
            assert!(Config::parse(&invalid).is_err());
        }
    }
}
