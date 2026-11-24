//! Explicit opt-in for repository CI-status repairs.
use super::{IssueRepository, fields, string};
use crate::json::Value;
use std::{collections::BTreeSet, net::SocketAddr};
pub(super) fn parse(value: Option<Value>, address: SocketAddr) -> Result<Vec<IssueRepository>, ()> {
    let rows = match value {
        None => return Ok(vec![]),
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
                "clone_url",
            ],
        )?;
        let tenant = string(&row, "tenant_id")?.to_owned();
        let workspace = string(&row, "workspace_id")?.to_owned();
        let repository = string(&row, "repository")?.to_owned();
        let worker = string(&row, "worker")?.to_owned();
        let model = string(&row, "model")?.to_owned();
        let clone_url = string(&row, "clone_url")?.to_owned();
        if [&tenant, &workspace, &repository, &worker, &model]
            .iter()
            .any(|s| s.len() > 255)
            || matches!(workspace.as_str(), "global" | "__pending__")
            || !seen.insert(repository.to_ascii_lowercase())
        {
            return Err(());
        }
        super::super::issue_plan::Client::new(address, &repository, &clone_url, "validation-only")
            .map_err(|_| ())?;
        result.push(IssueRepository {
            tenant,
            workspace,
            repository,
            worker,
            model,
            clone_url,
        });
    }
    Ok(result)
}
