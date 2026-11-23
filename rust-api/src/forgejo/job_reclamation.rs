//! Remote durability proof for a stopped Job's local Git audit. This does not
//! authorize deletion: the caller must also establish terminal task/Job state.
use super::{
    client::{Client, object, segment},
    job_environment::branch,
    publisher::Error,
};
use crate::json::{Object, Value};
fn text<'a>(o: &'a Object, key: &str) -> Option<&'a str> {
    match o.get(key) {
        Some(Value::String(v)) => Some(v),
        _ => None,
    }
}
fn sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
impl Client {
    /// Validate current remote refs, never cached tracking refs. Malformed or
    /// negative evidence is false; transport/auth failures remain errors.
    pub fn job_audit_remote(
        &self,
        audit: &Object,
        legacy_branch: Option<&str>,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let (root, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        let mut default = None;
        if let Some(heads) = audit.get("local_branch_heads") {
            // Empty maps were emitted by legacy audits; they still require the
            // legacy eligibility flag and an independently checked head.
            match heads {
                Value::Object(heads) if heads.is_empty() => (),
                Value::Null => (),
                Value::Object(heads) => {
                    if heads.len() > 32
                        || audit.get("workspace_clean") != Some(&Value::Bool(true))
                        || audit.get("stash_empty") != Some(&Value::Bool(true))
                        || text(audit, "audit_diagnostic") != Some("audit_local_refs_only")
                    {
                        return Ok(false);
                    }
                    // Validate the entire audit before any network access.
                    let mut branches = Vec::new();
                    for (name, value) in heads.iter() {
                        let Some(name) = name.strip_prefix("refs/heads/").filter(|s| branch(s))
                        else {
                            return Ok(false);
                        };
                        let Value::String(head) = value else {
                            return Ok(false);
                        };
                        if !sha(head) {
                            return Ok(false);
                        }
                        branches.push((name, head.as_str()));
                    }
                    for (name, head) in branches {
                        if self.job_branch_contains(root, name, head, &mut authorize)? {
                            continue;
                        }
                        let base = match &default {
                            Some(v) => v,
                            None => default.insert(self.job_default_branch(root, &mut authorize)?),
                        };
                        if !self.job_branch_contains(root, base, head, &mut authorize)? {
                            return Ok(false);
                        }
                    }
                    authorize()?;
                    return Ok(true);
                }
                _ => return Ok(false),
            }
        }
        if audit.get("cleanup_eligible") != Some(&Value::Bool(true)) {
            return Ok(false);
        }
        let Some(name) = legacy_branch.filter(|s| branch(s)) else {
            return Ok(false);
        };
        let Some(head) = text(audit, "head_sha").filter(|s| sha(s)) else {
            return Ok(false);
        };
        // Legacy evidence only permits an exact named-branch match. Default
        // ancestry is acceptable only if the named branch no longer exists.
        match self.job_branch_tip(root, name, &mut authorize)? {
            Some(tip) => {
                authorize()?;
                Ok(tip == head)
            }
            None => {
                let base = self.job_default_branch(root, &mut authorize)?;
                self.job_branch_contains(root, &base, head, &mut authorize)
            }
        }
    }
    fn job_default_branch(
        &self,
        root: &str,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<String, Error> {
        authorize()?;
        let response = self.http.get_json(root).map_err(|_| Error::Unavailable)?;
        authorize()?;
        let repo = object(response).map_err(|_| Error::Unavailable)?;
        if text(&repo, "full_name") != Some(self.repository()) {
            return Err(Error::Unavailable);
        }
        text(&repo, "default_branch")
            .filter(|s| branch(s))
            .map(str::to_owned)
            .ok_or(Error::Unavailable)
    }
    fn job_branch_tip(
        &self,
        root: &str,
        name: &str,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<String>, Error> {
        authorize()?;
        let response = self
            .http
            .get_json(&format!("{root}/branches/{}", segment(name)))
            .map_err(|_| Error::Unavailable)?;
        authorize()?;
        if response.status == 404 {
            return Ok(None);
        }
        let result = object(response).map_err(|_| Error::Unavailable)?;
        if text(&result, "name") != Some(name) {
            return Err(Error::Unavailable);
        }
        let Some(Value::Object(commit)) = result.get("commit") else {
            return Err(Error::Unavailable);
        };
        text(commit, "id")
            .filter(|s| sha(s))
            .map(|s| Some(s.to_owned()))
            .ok_or(Error::Unavailable)
    }
    fn job_branch_contains(
        &self,
        root: &str,
        name: &str,
        head: &str,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let Some(tip) = self.job_branch_tip(root, name, authorize)? else {
            return Ok(false);
        };
        if tip == head {
            return Ok(true);
        }
        authorize()?;
        let response = self
            .http
            .get_json(&format!("{root}/compare/{tip}...{head}"))
            .map_err(|_| Error::Unavailable)?;
        authorize()?;
        let comparison = object(response).map_err(|_| Error::Unavailable)?;
        Ok(comparison.get("total_commits") == Some(&Value::from(0_u64))
            && comparison.get("commits") == Some(&Value::Array(vec![])))
    }
}
