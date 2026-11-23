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
    pub(crate) temporal: Option<Temporal>,
    pub(crate) review: Option<Review>,
}
pub(crate) struct Temporal {
    pub(crate) address: SocketAddr,
    pub(crate) namespace: String,
    pub(crate) run_id: String,
    pub(crate) token_file: PathBuf,
}
pub(crate) struct Review {
    pub(crate) number: u64,
    pub(crate) model: String,
    pub(crate) priority: u32,
    pub(crate) timeout: u32,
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
            let review = match required.remove("review") {
                None => None,
                Some(Value::Object(settings)) => {
                    fields(
                        &settings,
                        &["number", "model", "priority", "timeout_seconds"],
                    )?;
                    let pr_number = number(&settings, "number")?;
                    let model = string(&settings, "model")?.to_owned();
                    let priority = number(&settings, "priority")?;
                    let timeout = number(&settings, "timeout_seconds")?;
                    if pr_number == 0
                        || pr_number > i64::MAX as u64
                        || model.len() > 255
                        || priority > 100
                        || !(1..=604800).contains(&timeout)
                    {
                        return Err(());
                    }
                    Some(Review {
                        number: pr_number,
                        model,
                        priority: priority as u32,
                        timeout: timeout as u32,
                    })
                }
                _ => return Err(()),
            };
            let temporal = match required.remove("temporal") {
                None => None,
                Some(Value::Object(settings)) => {
                    fields(&settings, &["address", "namespace", "run_id", "token_file"])?;
                    let address = string(&settings, "address")?.parse().map_err(|_| ())?;
                    let namespace = string(&settings, "namespace")?.to_owned();
                    crate::temporal::Client::new(address, &namespace, "validation-only")
                        .map_err(|_| ())?;
                    let run_id = string(&settings, "run_id")?.to_owned();
                    if run_id.len() > 255
                        || matches!(run_id.as_str(), "." | "..")
                        || !run_id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    {
                        return Err(());
                    }
                    let token_file = PathBuf::from(string(&settings, "token_file")?);
                    if !token_file.is_absolute() {
                        return Err(());
                    }
                    Some(Temporal {
                        address,
                        namespace,
                        run_id,
                        token_file,
                    })
                }
                _ => return Err(()),
            };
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
                temporal,
                review,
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
        assert_eq!(config.bindings[0].terminal_issue, None);
        assert!(config.bindings[0].temporal.is_none());
        assert!(config.bindings[0].review.is_none());
        let review=VALID.replace("\"remote_task_id\":1",r#""remote_task_id":1,"review":{"number":9,"model":"provider:model","priority":7,"timeout_seconds":3600}"#);
        assert!(Config::parse(&review).unwrap().bindings[0].review.is_some());
        assert!(Config::parse(&review.replace("\"number\":9", "\"number\":0")).is_err());

        let temporal = VALID.replace("\"remote_task_id\":1", r#""remote_task_id":1,"temporal":{"address":"127.0.0.1:8233","namespace":"default","run_id":"run-1","token_file":"/run/temporal-token"}"#);
        assert!(
            Config::parse(&temporal).unwrap().bindings[0]
                .temporal
                .is_some()
        );
        assert!(Config::parse(&temporal.replace("/run/temporal-token", "relative")).is_err());
        assert!(Config::parse(&temporal.replace("127.0.0.1:8233", "192.0.2.1:8233")).is_err());

        let issue = VALID.replace(
            "\"remote_task_id\":1",
            "\"remote_task_id\":1,\"terminal_issue\":9",
        );
        assert_eq!(
            Config::parse(&issue).unwrap().bindings[0].terminal_issue,
            Some(9)
        );
        assert!(
            Config::parse(&issue.replace("\"terminal_issue\":9", "\"terminal_issue\":0")).is_err()
        );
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
