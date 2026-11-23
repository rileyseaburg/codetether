use super::{Options, Sender};
use crate::json::{self, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
pub struct Settings {
    pub sender: Sender,
    pub token_file: PathBuf,
    pub options: Options,
}
impl Settings {
    pub fn load(path: &Path) -> Result<Self, &'static str> {
        let raw = crate::forgejo::config::read(path, 16384)
            .map_err(|_| "unavailable reset-mail configuration")?;
        Self::parse(&raw, |path| {
            crate::forgejo::config::read(path, 4096).map_err(|_| ())
        })
        .map_err(|_| "invalid reset-mail configuration")
    }
    fn parse(raw: &str, read: impl FnOnce(&Path) -> Result<String, ()>) -> Result<Self, ()> {
        let Value::Object(o) = json::parse(raw).map_err(|_| ())? else {
            return Err(());
        };
        let fields = [
            "address",
            "api_key_file",
            "from_email",
            "reset_url",
            "token_file",
            "interval_seconds",
            "batch_size",
        ];
        if o.len() != fields.len() || o.keys().any(|k| !fields.contains(&k.as_str())) {
            return Err(());
        }
        let string = |k| match o.get(k) {
            Some(Value::String(s)) if !s.is_empty() => Ok(s.as_str()),
            _ => Err(()),
        };
        let number = |k| match o.get(k) {
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| ()),
            _ => Err(()),
        };
        let key = Path::new(string("api_key_file")?);
        let token_file = PathBuf::from(string("token_file")?);
        if !key.is_absolute() || !token_file.is_absolute() {
            return Err(());
        }
        let interval = number("interval_seconds")?;
        let batch = number("batch_size")?;
        if !(1..=3600).contains(&interval) || !(1..=25).contains(&batch) {
            return Err(());
        }
        let credential = read(key)?;
        let sender = Sender::new(
            string("address")?.parse().map_err(|_| ())?,
            credential.trim_end_matches(['\r', '\n']),
            string("from_email")?,
            string("reset_url")?,
        )
        .map_err(|_| ())?;
        Ok(Self {
            sender,
            token_file,
            options: Options {
                interval: Duration::from_secs(interval),
                batch_size: batch as u32,
            },
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_require_explicit_local_gateway_and_identity() {
        let raw = r#"{"address":"127.0.0.1:8095","api_key_file":"/run/mail-key","from_email":"auth@example.test","reset_url":"https://app.example.test/reset-password","token_file":"/run/workload.jwt","interval_seconds":30,"batch_size":10}"#;
        assert!(Settings::parse(raw, |_| Ok("synthetic-key\n".into())).is_ok());
        for (from, to) in [
            ("127.0.0.1:8095", "192.0.2.1:8095"),
            ("/run/mail-key", "relative"),
            ("/run/workload.jwt", "relative"),
            ("\"batch_size\":10", "\"batch_size\":0"),
            ("\"interval_seconds\":30", "\"interval_seconds\":3601"),
            ("https://app.example.test", "http://app.example.test"),
        ] {
            assert!(Settings::parse(&raw.replace(from, to), |_| Ok("key".into())).is_err());
        }
        assert!(Settings::parse(raw, |_| Err(())).is_err());
    }
}
