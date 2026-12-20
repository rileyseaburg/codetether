//! Tenant-scoped Forgejo links; registration is owned by the separate wiring step.
//! Examples assume that separately owned module registration, as required by this brief.
//! Example: `use codetether_api::postgres::ticket_forgejo::validate_repo_slug;`
/// REST dispatch. Example: `use codetether_api::postgres::ticket_forgejo::http::handle;`
pub mod http;
/// SQL storage. Example: `use codetether_api::postgres::ticket_forgejo::repo::list_links;`
pub mod repo;
/// Exact paths. Example: `use codetether_api::postgres::ticket_forgejo::routes::parse_links_route;`
pub mod routes;
#[cfg(test)]
mod tests;
use crate::{json::{Object, Value}, postgres::execution_claim::Error};

/// Accept an ASCII owner/repository with 1..=128 bytes per component and no `..`.
/// ```rust
/// use codetether_api::postgres::ticket_forgejo::validate_repo_slug;
/// assert!(validate_repo_slug("owner/repo"));
/// assert!(!validate_repo_slug("owner/../repo"));
/// ```
pub fn validate_repo_slug(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else { return false };
    [owner, name].iter().all(|s| (1..=128).contains(&s.len()) && !s.contains("..")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
}

fn validate_link_body(body: &Object) -> Result<(), Error> {
    if !body.contains_key("repository") || !body.contains_key("link_type") { return Err(Error::Invalid); }
    for (key, value) in body.iter() {
        let valid = match key.as_str() {
            "repository" => matches!(value, Value::String(s) if validate_repo_slug(s)),
            "link_type" => matches!(value, Value::String(s) if matches!(s.as_str(), "issue" | "pull_request" | "branch" | "commit")),
            "external_number" => matches!(value, Value::Null) || matches!(value, Value::Number(n) if n.as_str().parse::<i64>().is_ok_and(|n| n > 0)),
            "branch_name" | "head_sha" | "base_branch" | "external_url" | "merge_commit_sha" =>
                matches!(value, Value::Null) || matches!(value, Value::String(s) if !s.contains('\0')),
            "remote_state" => matches!(value, Value::String(s) if matches!(s.as_str(), "open" | "draft" | "closed" | "merged" | "deleted")),
            "is_draft" => matches!(value, Value::Bool(_)),
            "mergeable" => matches!(value, Value::Null | Value::Bool(_)),
            "ci_state" => matches!(value, Value::String(s) if matches!(s.as_str(), "unknown" | "pending" | "success" | "failure" | "error")),
            "ci_checks" => matches!(value, Value::Array(_)),
            "review_verdict" => matches!(value, Value::String(s) if matches!(s.as_str(), "pending" | "approved" | "changes_requested" | "blocked")),
            _ => false,
        };
        if !valid { return Err(Error::Invalid); }
    }
    Ok(())
}