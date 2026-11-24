//! Read-only discovery of existing automation PRs for a related issue.
//! A candidate is not execution authority: validate its fresh PR snapshot before use.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Limit,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Candidate {
    pub number: u64,
    pub issue: u64,
    pub branch: String,
    pub head_sha: String,
}
const PREFIX: &str = "codetether/issue-";
const NOISE: &[&str] = &[
    "error",
    "warn",
    "warning",
    "info",
    "level",
    "severity",
    "timestamp",
    "ti",
    "num",
    "message",
    "msg",
    "target",
    "span",
    "spans",
    "name",
    "id",
];
fn strip_pr(title: &str) -> &str {
    let s = title.trim_start();
    if !s.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("fix")) {
        return title;
    }
    let rest = &s[3..];
    if !rest.starts_with(char::is_whitespace) {
        return title;
    }
    let Some(rest) = rest.trim_start().strip_prefix('#') else {
        return title;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return title;
    }
    rest[digits..]
        .strip_prefix(':')
        .map(str::trim_start)
        .unwrap_or(title)
}
fn strip_log(title: &str) -> &str {
    let Some(s) = title.trim_start().strip_prefix('[') else {
        return title;
    };
    let Some((level, rest)) = s.split_once(']') else {
        return title;
    };
    if level.is_empty()
        || !level.bytes().all(|b| b.is_ascii_alphabetic())
        || !rest.starts_with(char::is_whitespace)
    {
        return title;
    }
    let Some((component, rest)) = rest.trim_start().split_once(':') else {
        return title;
    };
    if component.is_empty()
        || !component
            .chars()
            .all(|c| c.is_alphanumeric() || "_.-".contains(c))
    {
        return title;
    }
    rest.trim_start()
}
pub fn family_tokens(title: &str) -> Vec<String> {
    strip_log(strip_pr(title))
        .to_lowercase()
        .split(|c: char| !c.is_ascii_lowercase())
        .filter(|s| !s.is_empty() && !NOISE.contains(s))
        .map(str::to_owned)
        .collect()
}
pub fn same_family(left: &str, right: &str) -> bool {
    let a = family_tokens(left);
    let b = family_tokens(right);
    let len = 8.min(a.len()).min(b.len());
    len >= 4 && a[..len] == b[..len]
}
fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn number(value: Option<&Value>) -> Result<u64, Error> {
    value
        .and_then(super::client::number)
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)
}
pub struct Client {
    pub(super) http: LocalClient,
    pub(super) root: String,
}
impl Client {
    pub fn new(address: SocketAddr, repository: &str, token: &str) -> Result<Self, Error> {
        super::owner_identity::identities(repository, 1, &"0".repeat(40))
            .map_err(|_| Error::Invalid)?;
        let (owner, repo) = repository.split_once('/').ok_or(Error::Invalid)?;
        Ok(Self {
            http: LocalClient::new(address, Duration::from_secs(30))
                .map_err(|_| Error::Invalid)?
                .with_token(token)
                .map_err(|_| Error::Invalid)?,
            root: format!(
                "/api/v1/repos/{}/{}/pulls",
                super::client::segment(owner),
                super::client::segment(repo)
            ),
        })
    }
    /// Search up to 20 pages. An incomplete search never returns a partial winner.
    /// Existing work for this exact issue takes precedence over a related issue.
    pub fn find(
        &self,
        issue: u64,
        title: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<Candidate>, Error> {
        if issue == 0 || issue > i64::MAX as u64 || title.len() > 4096 || title.contains('\0') {
            return Err(Error::Invalid);
        }
        if family_tokens(title).len() < 4 {
            return Ok(None);
        }
        let own = format!("{PREFIX}{issue}");
        let mut best: Option<Candidate> = None;
        for page in 1..=20 {
            authorize()?;
            let response = self
                .http
                .get_json(&format!("{}?state=open&limit=50&page={page}", self.root))
                .map_err(|_| Error::Unavailable)?;
            authorize()?;
            if response.status != 200 {
                return Err(Error::Unavailable);
            }
            let Value::Array(rows) =
                json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?)
                    .map_err(|_| Error::Unavailable)?
            else {
                return Err(Error::Unavailable);
            };
            if rows.len() > 50 {
                return Err(Error::Limit);
            }
            for row in &rows {
                let Value::Object(row) = row else {
                    return Err(Error::Invalid);
                };
                match row.get("state") {
                    None => (),
                    Some(Value::String(s)) if s == "open" => (),
                    Some(Value::String(s)) if s == "closed" => continue,
                    _ => return Err(Error::Invalid),
                }
                match row.get("merged") {
                    None | Some(Value::Bool(false)) => (),
                    Some(Value::Bool(true)) => continue,
                    _ => return Err(Error::Invalid),
                }
                let Some(Value::Object(head)) = row.get("head") else {
                    return Err(Error::Invalid);
                };
                let branch = text(head, "ref")?;
                if branch == own {
                    return Ok(None);
                }
                let Some(suffix) = branch.strip_prefix(PREFIX) else {
                    continue;
                };
                if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let source_issue = suffix
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0 && *n <= i64::MAX as u64)
                    .ok_or(Error::Invalid)?;
                let candidate_title = text(row, "title")?;
                if candidate_title.len() > 4096 {
                    return Err(Error::Limit);
                }
                if !same_family(title, candidate_title) {
                    continue;
                }
                let number = number(row.get("number").or_else(|| row.get("index")))?;
                if row
                    .get("number")
                    .zip(row.get("index"))
                    .is_some_and(|(a, b)| a != b)
                {
                    return Err(Error::Invalid);
                }
                let sha = text(head, "sha")?;
                if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Error::Invalid);
                }
                if best.as_ref().is_none_or(|old| number < old.number) {
                    best = Some(Candidate {
                        number,
                        issue: source_issue,
                        branch: branch.into(),
                        head_sha: sha.to_ascii_lowercase(),
                    });
                }
            }
            if rows.len() < 50 {
                return Ok(best);
            }
        }
        Err(Error::Limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matching_ignores_log_noise_and_scores_but_requires_specific_identity() {
        let issue = "[ERROR] spotlessbinco: [FullAudit] Combined result: FAILED - Brand: ✗ (50) | Marketing: ✗ (70) | Copy: 308 chars avg";
        let pr = "Fix #6877: [ERROR] spotlessbinco: [FullAudit] Combined result: FAILED - Brand: ✓ (85) | Marketing: ✗ (70) | Copy: 228 chars avg";
        assert!(same_family(issue, pr));
        assert!(!same_family(
            issue,
            "Fix #1: [ERROR] spotlessbinco: GTM forward failed owner=frontend"
        ));
        assert!(
            family_tokens("[ERROR] spotlessbinco: {\"severity\":\"error\",\"timestamp\":\"<ti")
                .is_empty()
        );
        assert!(!same_family("error warning info", "error warning info"));
        assert_eq!(
            family_tokens(" Fix #9: [warn] app.core: one two three four 123"),
            vec!["one", "two", "three", "four"]
        );
    }
}
