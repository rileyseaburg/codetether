//! Explicit author routing and file-backed provenance keys.
use super::{fields, string};
use crate::json::Value;
use std::{collections::BTreeSet, path::PathBuf};
pub(crate) struct Repository {
    pub tenant: String,
    pub workspace: String,
    pub repository: String,
    pub worker: String,
    pub model: String,
    pub key_id: String,
    pub secret_file: PathBuf,
}
pub(super) fn parse(value: Option<Value>) -> Result<Vec<Repository>, ()> {
    let rows = match value {
        None => return Ok(Vec::new()),
        Some(Value::Array(rows)) if rows.len() <= 128 => rows,
        _ => return Err(()),
    };
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for row in rows {
        let Value::Object(row) = row else {
            return Err(());
        };
        fields(
            &row,
            &[
                "tenant_id",
                "workspace_id",
                "repository",
                "worker",
                "model",
                "provenance_key_id",
                "provenance_secret_file",
            ],
        )?;
        let tenant = string(&row, "tenant_id")?.to_owned();
        let workspace = string(&row, "workspace_id")?.to_owned();
        let repository = string(&row, "repository")?.to_owned();
        let worker = string(&row, "worker")?.to_owned();
        let model = string(&row, "model")?.to_owned();
        let key_id = string(&row, "provenance_key_id")?.to_owned();
        let secret_file = PathBuf::from(string(&row, "provenance_secret_file")?);
        let components: Vec<_> = repository.split('/').collect();
        if components.len() != 2
            || components.iter().any(|s| {
                s.is_empty()
                    || !s.as_bytes()[0].is_ascii_alphanumeric()
                    || !s
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
            })
            || [&tenant, &workspace, &repository, &worker, &model, &key_id]
                .iter()
                .any(|s| s.len() > 255)
            || matches!(workspace.as_str(), "global" | "__pending__")
            || !secret_file.is_absolute()
            || !seen.insert((repository.to_ascii_lowercase(), worker.clone()))
        {
            return Err(());
        }
        result.push(Repository {
            tenant,
            workspace,
            repository,
            worker,
            model,
            key_id,
            secret_file,
        });
    }
    Ok(result)
}
