//! Explicit finite-Job scheduler scopes and gateway credentials.
use crate::json::{Object, Value};
use std::{net::SocketAddr, path::PathBuf};
pub(crate) struct Config {
    pub tenant: String,
    pub workspace: String,
    pub repository: String,
    pub address: SocketAddr,
    pub namespace: String,
    pub template: String,
    pub token: PathBuf,
    pub limits: super::Limits,
    pub ttl: u32,
    pub allowed: Vec<String>,
    pub excluded: Vec<String>,
    pub temporal: Vec<Temporal>,
}
pub(crate) struct Temporal {
    pub remote_task: u64,
    pub run_id: String,
    pub address: SocketAddr,
    pub namespace: String,
    pub token: PathBuf,
}
fn workflows(value: Option<Value>) -> Result<Vec<Temporal>, ()> {
    let values = match value {
        None => return Ok(vec![]),
        Some(Value::Array(a)) if a.len() <= 128 => a,
        _ => return Err(()),
    };
    let mut seen = std::collections::BTreeSet::new();
    values
        .into_iter()
        .map(|v| {
            let Value::Object(o) = v else { return Err(()) };
            let keys = [
                "remote_task_id",
                "run_id",
                "address",
                "namespace",
                "token_file",
            ];
            if o.len() != keys.len() || o.keys().any(|k| !keys.contains(&k.as_str())) {
                return Err(());
            }
            let remote_task = num(&o, "remote_task_id", 1, i64::MAX as u64)?;
            if !seen.insert(remote_task) {
                return Err(());
            }
            let run_id = text(&o, "run_id")?;
            if run_id.len() > 255
                || matches!(run_id.as_str(), "." | "..")
                || !run_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            {
                return Err(());
            }
            let address = text(&o, "address")?.parse().map_err(|_| ())?;
            let namespace = text(&o, "namespace")?;
            crate::temporal::Client::new(address, &namespace, "validation-only").map_err(|_| ())?;
            let token = PathBuf::from(text(&o, "token_file")?);
            if !token.is_absolute() {
                return Err(());
            }
            Ok(Temporal {
                remote_task,
                run_id,
                address,
                namespace,
                token,
            })
        })
        .collect()
}
fn text(o: &Object, k: &str) -> Result<String, ()> {
    match o.get(k) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 2048 && !s.chars().any(char::is_control) =>
        {
            Ok(s.clone())
        }
        _ => Err(()),
    }
}
fn num(o: &Object, k: &str, min: u64, max: u64) -> Result<u64, ()> {
    let Some(Value::Number(n)) = o.get(k) else {
        return Err(());
    };
    let n = n.as_str().parse().map_err(|_| ())?;
    if n < min || n > max {
        return Err(());
    }
    Ok(n)
}
fn nodes(o: &mut Object, k: &str) -> Result<Vec<String>, ()> {
    match o.remove(k) {
        None => Ok(vec![]),
        Some(Value::Array(a)) if a.len() <= 256 => a
            .into_iter()
            .map(|v| match v {
                Value::String(s)
                    if !s.is_empty()
                        && s.len() <= 253
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)) =>
                {
                    Ok(s)
                }
                _ => Err(()),
            })
            .collect(),
        _ => Err(()),
    }
}
pub(crate) fn parse(value: Option<Value>) -> Result<Vec<Config>, ()> {
    let rows = match value {
        None => return Ok(vec![]),
        Some(Value::Array(a)) if a.len() <= 128 => a,
        _ => return Err(()),
    };
    let mut scopes = std::collections::BTreeSet::new();
    rows.into_iter()
        .map(|v| {
            let Value::Object(mut o) = v else {
                return Err(());
            };
            let temporal = workflows(o.remove("temporal_workflows"))?;
            let allowed = nodes(&mut o, "allowed_nodes")?;
            let excluded = nodes(&mut o, "excluded_nodes")?;
            let keys = [
                "tenant_id",
                "workspace_id",
                "repository",
                "address",
                "namespace",
                "template",
                "token_file",
                "coding_limit",
                "readonly_limit",
                "retained_limit",
                "ttl_seconds",
            ];
            if o.len() != keys.len() || o.keys().any(|k| !keys.contains(&k.as_str())) {
                return Err(());
            }
            let tenant = text(&o, "tenant_id")?;
            let workspace = text(&o, "workspace_id")?;
            let repository = text(&o, "repository")?;
            if matches!(workspace.as_str(), "global" | "__pending__")
                || !scopes.insert((
                    tenant.clone(),
                    workspace.clone(),
                    repository.to_ascii_lowercase(),
                ))
            {
                return Err(());
            }
            let address = text(&o, "address")?.parse().map_err(|_| ())?;
            let namespace = text(&o, "namespace")?;
            let template = text(&o, "template")?;
            super::kubernetes::Client::new(address, "validation-only", &namespace)
                .map_err(|_| ())?;
            crate::forgejo::client::Client::new(address, "validation-only", &repository, 1)
                .map_err(|_| ())?;
            if template.len() > 253
                || !template.split('.').all(|part| {
                    !part.is_empty()
                        && part.len() <= 63
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                        && part.as_bytes()[0].is_ascii_alphanumeric()
                        && part.as_bytes()[part.len() - 1].is_ascii_alphanumeric()
                })
            {
                return Err(());
            }
            let token = PathBuf::from(text(&o, "token_file")?);
            if !token.is_absolute() {
                return Err(());
            }
            Ok(Config {
                tenant,
                workspace,
                repository,
                address,
                namespace,
                template,
                token,
                allowed,
                excluded,
                temporal,
                limits: super::Limits {
                    coding: num(&o, "coding_limit", 1, 10000)? as usize,
                    readonly: num(&o, "readonly_limit", 1, 10000)? as usize,
                    retained: num(&o, "retained_limit", 1, 10000)? as usize,
                },
                ttl: num(&o, "ttl_seconds", 0, i32::MAX as u64)? as u32,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    const WORKFLOWS: &str = r#"[{"remote_task_id":7,"run_id":"run-1","address":"127.0.0.1:8233","namespace":"default","token_file":"/run/temporal-token"}]"#;
    #[test]
    fn workflow_bindings_require_pinned_unique_destinations() {
        let result = workflows(Some(crate::json::parse(WORKFLOWS).unwrap())).unwrap();
        assert_eq!(result[0].remote_task, 7);
        assert_eq!(result[0].run_id, "run-1");
        for (old, new) in [
            ("127.0.0.1:8233", "192.168.1.1:8233"),
            ("run-1", ""),
            ("/run/temporal-token", "relative"),
            ("\"remote_task_id\":7", "\"remote_task_id\":0"),
        ] {
            assert!(
                workflows(Some(
                    crate::json::parse(&WORKFLOWS.replace(old, new)).unwrap()
                ))
                .is_err()
            );
        }
        let Value::Array(mut a) = crate::json::parse(WORKFLOWS).unwrap() else {
            panic!()
        };
        a.push(a[0].clone());
        assert!(workflows(Some(Value::Array(a))).is_err());
    }
}
