//! Trusted inbound webhook bindings, loaded independently of event payloads.
use crate::json::{self, Object, Value};
use std::path::{Path, PathBuf};

pub struct Repository {
    pub(crate) tenant: String,
    pub(crate) repository: String,
    pub(crate) workspace: String,
    pub(crate) worker: String,
    pub(crate) model: String,
}
pub struct Config {
    pub(crate) signing_secret: PathBuf,
    pub(crate) service_token: PathBuf,
    pub(crate) repositories: Vec<Repository>,
}
fn fields(o: &Object, keys: &[&str]) -> Result<(), ()> {
    if o.len() != keys.len() || o.keys().any(|k| !keys.contains(&k.as_str())) {
        Err(())
    } else {
        Ok(())
    }
}
fn string(o: &Object, key: &str, max: usize) -> Result<String, ()> {
    match o.get(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control) =>
        {
            Ok(s.clone())
        }
        _ => Err(()),
    }
}
impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        super::config::read(path, 128 * 1024)
            .and_then(|s| Self::parse(&s))
            .map_err(|_| "invalid Forgejo webhook configuration".into())
    }
    fn parse(source: &str) -> Result<Self, ()> {
        let Value::Object(root) = json::parse(source).map_err(|_| ())? else {
            return Err(());
        };
        fields(
            &root,
            &["signing_secret_file", "service_token_file", "repositories"],
        )?;
        let signing_secret = PathBuf::from(string(&root, "signing_secret_file", 4096)?);
        let service_token = PathBuf::from(string(&root, "service_token_file", 4096)?);
        if !signing_secret.is_absolute() || !service_token.is_absolute() {
            return Err(());
        }
        let Some(Value::Array(rows)) = root.get("repositories") else {
            return Err(());
        };
        if rows.is_empty() || rows.len() > 128 {
            return Err(());
        }
        let mut repositories = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for row in rows {
            let Value::Object(o) = row else {
                return Err(());
            };
            fields(
                o,
                &["tenant_id", "repository", "workspace_id", "worker", "model"],
            )?;
            let repository = string(o, "repository", 511)?;
            super::owner_identity::identities(&repository, 1, &"0".repeat(40)).map_err(|_| ())?;
            if !seen.insert(repository.to_ascii_lowercase()) {
                return Err(());
            }
            repositories.push(Repository {
                tenant: string(o, "tenant_id", 255)?,
                repository,
                workspace: string(o, "workspace_id", 255)?,
                worker: string(o, "worker", 255)?,
                model: string(o, "model", 255)?,
            });
        }
        Ok(Self {
            signing_secret,
            service_token,
            repositories,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const VALID: &str = r#"{"signing_secret_file":"/run/secret","service_token_file":"/run/service","repositories":[{"tenant_id":"t","repository":"owner/repo","workspace_id":"w","worker":"safe","model":"provider:model"}]}"#;
    #[test]
    fn bindings_are_strict_and_unambiguous() {
        assert!(Config::parse(VALID).is_ok());
        for invalid in [
            VALID.replace("/run/secret", "relative"),
            VALID.replace("owner/repo", "owner/../repo"),
            VALID.replace("\"tenant_id\":\"t\"", "\"tenant_id\":\"\""),
            VALID.replace(
                "\"worker\":\"safe\"",
                "\"worker\":\"safe\",\"url\":\"http://attacker\"",
            ),
        ] {
            assert!(Config::parse(&invalid).is_err());
        }
        let Value::Object(mut root) = json::parse(VALID).unwrap() else {
            panic!()
        };
        let Some(Value::Array(mut rows)) = root.remove("repositories") else {
            panic!()
        };
        rows.push(rows[0].clone());
        root.insert("repositories".into(), Value::Array(rows));
        assert!(Config::parse(&json::encode(&Value::Object(root))).is_err());
    }
}
