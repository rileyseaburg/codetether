//! Remote evidence of repair progress; worker output is never proof of a push.
use super::{
    client::{Client, number, object},
    publisher::Error,
    pull_request::PullRequest,
    retry_checks,
};
use crate::json::{Object, Value};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, PartialEq, Eq)]
pub enum Progress {
    NewHead { head: String },
    Validation { head: String },
    Unverified { reason: &'static str },
    Closed,
}
fn sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}
fn text<'a>(o: &'a Object, key: &str) -> Option<&'a str> {
    match o.get(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
/// Validate a complete bounded comparison, including ancestry reachable from the
/// proposed new head. A disconnected commit mentioning old is insufficient.
pub fn changed_descendant(comparison: &Object, old: &str, new: &str) -> bool {
    if !sha(old) || !sha(new) || old.eq_ignore_ascii_case(new) {
        return false;
    }
    let Some(Value::Array(commits)) = comparison.get("commits") else {
        return false;
    };
    let Some(Value::Array(files)) = comparison.get("files") else {
        return false;
    };
    if commits.is_empty()
        || commits.len() > 2048
        || files.is_empty()
        || files.len() > 100_000
        || comparison.get("total_commits").and_then(number) != Some(commits.len() as u64)
    {
        return false;
    }
    if files.iter().any(|f|!matches!(f,Value::Object(f) if text(f,"filename").is_some_and(|s|!s.is_empty() && s.len()<=4096))) {return false}
    let mut graph = BTreeMap::new();
    for c in commits {
        let Value::Object(c) = c else { return false };
        let Some(id) = text(c, "sha").filter(|s| sha(s)) else {
            return false;
        };
        let Some(Value::Array(parents)) = c.get("parents") else {
            return false;
        };
        if parents.len() > 128 {
            return false;
        }
        let mut edges = BTreeSet::new();
        for parent in parents {
            let Value::Object(p) = parent else {
                return false;
            };
            let Some(p) = text(p, "sha").filter(|s| sha(s)) else {
                return false;
            };
            if !edges.insert(p.to_ascii_lowercase()) {
                return false;
            }
        }
        if graph.insert(id.to_ascii_lowercase(), edges).is_some() {
            return false;
        }
    }
    // Detect malformed cyclic evidence without recursive stack growth.
    let mut colors = BTreeMap::new();
    for root in graph.keys() {
        let mut stack = vec![(root.as_str(), false)];
        while let Some((id, exit)) = stack.pop() {
            if exit {
                colors.insert(id, 2_u8);
                continue;
            }
            match colors.get(id) {
                Some(1) => return false,
                Some(2) => continue,
                _ => (),
            }
            let Some(parents) = graph.get(id) else {
                continue;
            };
            colors.insert(id, 1);
            stack.push((id, true));
            for parent in parents {
                stack.push((parent.as_str(), false));
            }
        }
    }
    let old = old.to_ascii_lowercase();
    let new = new.to_ascii_lowercase();
    if !graph.contains_key(&new) {
        return false;
    }
    let mut pending = vec![new.as_str()];
    let mut seen = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if id == old {
            return true;
        }
        if !seen.insert(id) {
            continue;
        }
        if let Some(parents) = graph.get(id) {
            pending.extend(parents.iter().map(String::as_str));
        }
    }
    false
}
fn pr(
    row: Object,
    expected: u64,
    repository: &str,
    branch: &str,
) -> Result<(PullRequest, String), Error> {
    let Some(Value::Object(head)) = row.get("head") else {
        return Err(Error::Unavailable);
    };
    let Some(Value::Object(repo)) = head.get("repo") else {
        return Err(Error::Unavailable);
    };
    if text(repo, "full_name") != Some(repository) || text(head, "ref") != Some(branch) {
        return Err(Error::Unavailable);
    }
    let parsed = PullRequest::parse(row.clone(), expected)?;
    if !parsed.open {
        return Ok((parsed, String::new()));
    }
    let hash = parsed.head_sha.clone();
    super::review_capture::bound(row, expected, &hash)
}
impl Client {
    /// Caller verifies the recovery task has completed and supplies trusted
    /// required-check policy. Every HTTP read rechecks current authorization.
    pub fn observe_recovery_progress(
        &self,
        number: u64,
        old: &str,
        branch: &str,
        previous: &Object,
        required: &[String],
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Progress, Error> {
        if !sha(old)
            || branch.is_empty()
            || branch.len() > 1024
            || branch.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let (before, base) = pr(
            self.pull_request_record(number, &mut authorize)?,
            number,
            self.repository(),
            branch,
        )?;
        if !before.open {
            return Ok(Progress::Closed);
        }
        let progress = if !before.head_sha.eq_ignore_ascii_case(old) {
            let (repo, _) = self
                .path
                .rsplit_once("/agent/tasks/")
                .ok_or(Error::Invalid)?;
            authorize()?;
            let response = self
                .http
                .get_json(&format!(
                    "{repo}/compare/{old}...{}?files=true&verification=false",
                    before.head_sha
                ))
                .map_err(|_| Error::Unavailable)?;
            if response.status != 200 {
                return Err(Error::Unavailable);
            }
            let comparison = object(response).map_err(|_| Error::Unavailable)?;
            if changed_descendant(&comparison, old, &before.head_sha) {
                Progress::NewHead {
                    head: before.head_sha.clone(),
                }
            } else {
                Progress::Unverified {
                    reason: "empty_or_unverifiable_commit",
                }
            }
        } else {
            let checks = self.review_checks(&before.head_sha, &mut authorize)?;
            let policy: Vec<_> = required
                .iter()
                .filter(|s| !s.to_lowercase().contains("codetether"))
                .cloned()
                .collect();
            let success = retry_checks::settled(&policy, &checks).filter(|states| {
                states
                    .values()
                    .all(|v| *v == Value::String("success".into()))
            });
            if success.is_some_and(|states| !retry_checks::previously_seen(&states, previous)) {
                Progress::Validation {
                    head: before.head_sha.clone(),
                }
            } else {
                Progress::Unverified {
                    reason: "no_verified_commit_or_validation",
                }
            }
        };
        let (after, last_base) = pr(
            self.pull_request_record(number, &mut authorize)?,
            number,
            self.repository(),
            branch,
        )?;
        if !after.open || after.head_sha != before.head_sha || last_base != base {
            return Err(Error::Unavailable);
        }
        Ok(progress)
    }
}
