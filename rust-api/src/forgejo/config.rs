//! Operator-owned configuration; request/task metadata never supplies destinations.
use crate::json::{self, Object, Value};
use std::{
    fs::File,
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) struct Binding {
    pub(crate) tenant: String,
    pub(crate) task: String,
    pub(crate) repository: String,
    pub(crate) remote_task: u64,
    pub(crate) terminal_lifecycle: bool,
    pub(crate) terminal_issue: Option<u64>,
}
pub struct Config {
    pub(crate) address: SocketAddr,
    pub(crate) forgejo_token: PathBuf,
    pub(crate) service_token: PathBuf,
    pub(crate) interval: Duration,
    pub(crate) bindings: Vec<Binding>,
}
impl Config {
    pub fn from_environment() -> Result<Option<Self>, String> {
        match std::env::var("CODETETHER_FORGEJO_PUBLICATION_FILE") {
            Ok(path) => Self::load(Path::new(&path)).map(Some),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(_) => Err("invalid Forgejo publication configuration path".into()),
        }
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let source =
            read(path, 128 * 1024).map_err(|_| "cannot read Forgejo publication configuration")?;
        Self::parse(&source).map_err(|_| "invalid Forgejo publication configuration".into())
    }
    fn parse(source: &str) -> Result<Self, ()> {
        let Value::Object(root) = json::parse(source).map_err(|_| ())? else {
            return Err(());
        };
        fields(
            &root,
            &[
                "address",
                "forgejo_token_file",
                "service_token_file",
                "interval_seconds",
                "bindings",
            ],
        )?;
        let address: SocketAddr = string(&root, "address")?.parse().map_err(|_| ())?;
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(());
        }
        let forgejo_token = PathBuf::from(string(&root, "forgejo_token_file")?);
        let service_token = PathBuf::from(string(&root, "service_token_file")?);
        if !forgejo_token.is_absolute() || !service_token.is_absolute() {
            return Err(());
        }
        let interval = number(&root, "interval_seconds")?;
        if !(1..=3600).contains(&interval) {
            return Err(());
        }
        let Some(Value::Array(rows)) = root.get("bindings") else {
            return Err(());
        };
        if rows.is_empty() || rows.len() > 128 {
            return Err(());
        }
        let mut bindings = Vec::new();
        let mut local = std::collections::BTreeSet::new();
        let mut remote = std::collections::BTreeSet::new();
        for row in rows {
            let Value::Object(row) = row else {
                return Err(());
            };
            let mut required = row.clone();
            let terminal_issue = match required.remove("terminal_issue") {
                None => None,
                Some(Value::Number(n)) => Some(
                    n.as_str()
                        .parse::<u64>()
                        .ok()
                        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
                        .ok_or(())?,
                ),
                _ => return Err(()),
            };
            let terminal_lifecycle = match required.remove("terminal_lifecycle") {
                None | Some(Value::Bool(false)) => false,
                Some(Value::Bool(true)) => true,
                _ => return Err(()),
            };
            fields(
                &required,
                &["tenant_id", "task_id", "repository", "remote_task_id"],
            )?;
            let tenant = string(row, "tenant_id")?.to_owned();
            let task = string(row, "task_id")?.to_owned();
            let repository = string(row, "repository")?.to_owned();
            let remote_task = number(row, "remote_task_id")?;
            super::client::Client::new(address, "validation-only", &repository, remote_task)
                .map_err(|_| ())?;
            if !local.insert((tenant.clone(), task.clone()))
                || !remote.insert((repository.clone(), remote_task))
            {
                return Err(());
            }
            bindings.push(Binding {
                tenant,
                task,
                repository,
                remote_task,
                terminal_lifecycle,
                terminal_issue,
            });
        }
        Ok(Self {
            address,
            forgejo_token,
            service_token,
            interval: Duration::from_secs(interval),
            bindings,
        })
    }
}
pub(crate) fn read(path: &Path, limit: u64) -> Result<String, ()> {
    if !path.is_absolute() {
        return Err(());
    }
    let file = File::open(path).map_err(|_| ())?;
    if !file.metadata().map_err(|_| ())?.is_file() {
        return Err(());
    }
    let mut value = String::new();
    file.take(limit + 1)
        .read_to_string(&mut value)
        .map_err(|_| ())?;
    if value.len() as u64 > limit {
        return Err(());
    }
    Ok(value)
}
fn fields(object: &Object, names: &[&str]) -> Result<(), ()> {
    if object.len() != names.len() || object.keys().any(|k| !names.contains(&k.as_str())) {
        Err(())
    } else {
        Ok(())
    }
}
fn string<'a>(object: &'a Object, key: &str) -> Result<&'a str, ()> {
    match object.get(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 2048 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(()),
    }
}
fn number(object: &Object, key: &str) -> Result<u64, ()> {
    match object.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| ()),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const VALID: &str = r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/forgejo-token","service_token_file":"/run/service-token","interval_seconds":20,"bindings":[{"tenant_id":"t","task_id":"task","repository":"owner/repo","remote_task_id":1}]}"#;
    #[test]
    fn strict_configuration_requires_unique_trusted_destinations() {
        let config = Config::parse(VALID).unwrap();
        assert_eq!(config.bindings.len(), 1);
        assert!(!config.bindings[0].terminal_lifecycle);
        assert_eq!(config.bindings[0].terminal_issue,None);
        let issue = VALID.replace("\"remote_task_id\":1", "\"remote_task_id\":1,\"terminal_issue\":9");
        assert_eq!(Config::parse(&issue).unwrap().bindings[0].terminal_issue,Some(9));
        assert!(Config::parse(&issue.replace("\"terminal_issue\":9", "\"terminal_issue\":0")).is_err());
        let enabled = VALID.replace(
            "\"remote_task_id\":1",
            "\"remote_task_id\":1,\"terminal_lifecycle\":true",
        );
        assert!(Config::parse(&enabled).unwrap().bindings[0].terminal_lifecycle);
        assert!(Config::parse(&enabled.replace("true", "\"true\"")).is_err());
        assert_eq!(config.interval, Duration::from_secs(20));
        for invalid in [
            VALID.replace("127.0.0.1", "192.0.2.1"),
            VALID.replace("/run/service-token", "relative"),
            VALID.replace("\"interval_seconds\":20", "\"interval_seconds\":0"),
            VALID.replace("owner/repo", "owner/../repo"),
            VALID.replace("\"remote_task_id\":1", "\"remote_task_id\":0"),
            VALID.replace("\"address\"", "\"typo\""),
        ] {
            assert!(Config::parse(&invalid).is_err());
        }
        let duplicate=VALID.replace("}]}","},{\"tenant_id\":\"t\",\"task_id\":\"other\",\"repository\":\"owner/repo\",\"remote_task_id\":1}]}");
        assert!(Config::parse(&duplicate).is_err());
    }
}
