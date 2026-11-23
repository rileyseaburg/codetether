//! Explicit local-process configuration, loaded once from a deployment-owned file.
use super::{agent_runtime, usage};
use crate::json::{self, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};
pub struct Settings {
    executable: PathBuf,
    bearer: String,
    environment: BTreeMap<String, String>,
    first_port: u16,
    last_port: u16,
    timeout: u64,
}
impl Settings {
    pub fn load(path: &Path) -> Result<Self, &'static str> {
        let raw = crate::forgejo::config::read(path, 65536)
            .map_err(|_| "local agent configuration unavailable")?;
        Self::parse(&raw)
    }
    fn parse(raw: &str) -> Result<Self, &'static str> {
        let invalid = "invalid local agent configuration";
        let Value::Object(o) = json::parse(raw).map_err(|_| invalid)? else {
            return Err(invalid);
        };
        if o.keys().any(|k| {
            !matches!(
                k.as_str(),
                "executable"
                    | "bearer_file"
                    | "environment"
                    | "first_port"
                    | "last_port"
                    | "startup_timeout_seconds"
            )
        }) {
            return Err(invalid);
        }
        let path = |key: &str| -> Result<PathBuf, &'static str> {
            match o.get(key) {
                Some(Value::String(s)) if !s.contains('\0') && Path::new(s).is_absolute() => {
                    Ok(PathBuf::from(s))
                }
                _ => Err(invalid),
            }
        };
        let executable = path("executable")?;
        if !executable.is_file() {
            return Err(invalid);
        }
        let token_file = path("bearer_file")?;
        let number = |key: &str, default: u64| -> Result<u64, &'static str> {
            match o.get(key) {
                None => Ok(default),
                Some(Value::Number(n)) => n.as_str().parse().map_err(|_| invalid),
                _ => Err(invalid),
            }
        };
        let first = number("first_port", 4096)?;
        let last = number("last_port", first.saturating_add(31))?;
        let timeout = number("startup_timeout_seconds", 10)?;
        if first == 0
            || last > 65535
            || first > last
            || last - first >= 1024
            || !(1..=60).contains(&timeout)
        {
            return Err(invalid);
        }
        let mut environment = BTreeMap::new();
        match o.get("environment") {
            None => {}
            Some(Value::Object(env)) => {
                for (key, value) in env.iter() {
                    let Value::String(value) = value else {
                        return Err(invalid);
                    };
                    if key.is_empty()
                        || key.contains(['=', '\0'])
                        || value.contains('\0')
                        || matches!(key.as_str(), "CODETETHER_AUTH_TOKEN" | "NO_COLOR")
                    {
                        return Err(invalid);
                    }
                    environment.insert(key.clone(), value.clone());
                }
            }
            _ => return Err(invalid),
        }
        let bearer = crate::forgejo::config::read(&token_file, 16384)
            .map_err(|_| "local agent credential unavailable")?
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        crate::http::client::LocalClient::new(
            ([127, 0, 0, 1], first as u16).into(),
            Duration::from_secs(1),
        )
        .and_then(|c| c.with_bearer(&bearer))
        .map_err(|_| "invalid local agent credential")?;
        Ok(Self {
            executable,
            bearer,
            environment,
            first_port: first as u16,
            last_port: last as u16,
            timeout,
        })
    }
    pub fn into_config(self, database: usage::Config) -> agent_runtime::Config {
        agent_runtime::Config {
            executable: self.executable,
            bearer: self.bearer,
            environment: self.environment,
            first_port: self.first_port,
            last_port: self.last_port,
            database,
            startup_timeout: Duration::from_secs(self.timeout),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_untrusted_configuration_before_loading_credentials() {
        for raw in [
            "null",
            r#"{"executable":"relative","bearer_file":"/missing"}"#,
            r#"{"executable":"/missing","bearer_file":"/missing","unknown":true}"#,
        ] {
            assert!(Settings::parse(raw).is_err());
        }
        assert!(Settings::load(Path::new("relative")).is_err());
    }
}
