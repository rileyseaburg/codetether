//! Checkout plans from GitHub API snapshots. Fetches must use the configured
//! authenticated GitHub destination; webhook-provided repository URLs are unused.
use crate::json::{Object, Value};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Fork,
    Closed,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Checkout {
    pub repository: String,
    pub title: String,
    pub description: String,
    pub clone_url: String,
    pub checkout_branch: String,
    pub work_branch: String,
    pub base_branch: String,
    pub head_sha: String,
    pub number: u64,
    pub pull_request: bool,
}
fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn description(o: &Object) -> Result<String, Error> {
    match o.get("body") {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) if s.len() <= 256 * 1024 && !s.contains('\0') => Ok(s.clone()),
        _ => Err(Error::Invalid),
    }
}
fn title(o: &Object) -> Result<String, Error> {
    let s = text(o, "title")?;
    if s.is_empty() || s.len() > 4096 || s.contains('\0') {
        return Err(Error::Invalid);
    }
    Ok(s.into())
}
fn object<'a>(o: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match o.get(key) {
        Some(Value::Object(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn number(o: &Object, expected: u64) -> Result<(), Error> {
    if expected == 0 || expected > i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    match o.get("number") {
        Some(Value::Number(n)) if n.as_str().parse::<u64>().ok() == Some(expected) => Ok(()),
        _ => Err(Error::Invalid),
    }
}
pub(super) fn repository(name: &str) -> Result<String, Error> {
    let parts = name.split('/').collect::<Vec<_>>();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || p.len() > 255
                || matches!(*p, "." | "..")
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
    {
        return Err(Error::Invalid);
    }
    Ok(format!("https://github.com/{name}.git"))
}
pub(crate) fn branch(name: &str) -> Result<String, Error> {
    if name.is_empty()
        || name.len() > 1024
        || name == "@"
        || name.starts_with('-')
        || name.contains("..")
        || name.contains("@{")
        || name.ends_with('.')
        || name.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
        || name
            .split('/')
            .any(|p| p.is_empty() || p.starts_with('.') || p.ends_with(".lock"))
    {
        return Err(Error::Invalid);
    }
    Ok(name.to_owned())
}
pub(super) fn sha(value: &str) -> Result<String, Error> {
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    Ok(value.to_ascii_lowercase())
}
impl Checkout {
    pub fn pull_request(
        expected_repository: &str,
        expected_number: u64,
        snapshot: &Object,
    ) -> Result<Self, Error> {
        let clone_url = repository(expected_repository)?;
        number(snapshot, expected_number)?;
        if text(snapshot, "state")? != "open" || snapshot.get("merged") != Some(&Value::Bool(false))
        {
            return Err(Error::Closed);
        }
        let head = object(snapshot, "head")?;
        let base = object(snapshot, "base")?;
        if text(object(base, "repo")?, "full_name")? != expected_repository {
            return Err(Error::Invalid);
        }
        if text(object(head, "repo")?, "full_name")? != expected_repository {
            return Err(Error::Fork);
        }
        let head_branch = branch(text(head, "ref")?)?;
        Ok(Self {
            repository: expected_repository.to_owned(),
            clone_url,
            checkout_branch: head_branch.clone(),
            work_branch: head_branch,
            base_branch: branch(text(base, "ref")?)?,
            head_sha: sha(text(head, "sha")?)?,
            number: expected_number,
            pull_request: true,
            title: title(snapshot)?,
            description: description(snapshot)?,
        })
    }
    /// `base_ref` must be the GET git/ref/heads/<default_branch> response.
    pub fn issue(
        expected_repository: &str,
        expected_number: u64,
        repo: &Object,
        issue: &Object,
        base_ref: &Object,
    ) -> Result<Self, Error> {
        let clone_url = repository(expected_repository)?;
        number(issue, expected_number)?;
        if text(repo, "full_name")? != expected_repository || issue.contains_key("pull_request") {
            return Err(Error::Invalid);
        }
        if text(issue, "state")? != "open" {
            return Err(Error::Closed);
        }
        let base = branch(text(repo, "default_branch")?)?;
        if text(base_ref, "ref")? != format!("refs/heads/{base}") {
            return Err(Error::Invalid);
        }
        let commit = object(base_ref, "object")?;
        if text(commit, "type")? != "commit" {
            return Err(Error::Invalid);
        }
        Ok(Self {
            repository: expected_repository.to_owned(),
            clone_url,
            checkout_branch: base.clone(),
            work_branch: format!("codetether/issue-{expected_number}"),
            base_branch: base,
            head_sha: sha(text(commit, "sha")?)?,
            number: expected_number,
            pull_request: false,
            title: title(issue)?,
            description: description(issue)?,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn parse(s: &str) -> Object {
        let Value::Object(o) = crate::json::parse(s).unwrap() else {
            panic!()
        };
        o
    }
    const PR: &str = r#"{"number":42,"title":"Fix parser","body":"Preserve unicode: café\nHandle errors.","state":"open","merged":false,"head":{"ref":"fix/one","sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","repo":{"full_name":"owner/repo","clone_url":"https://attacker.test/other.git"}},"base":{"ref":"main","repo":{"full_name":"owner/repo"}}}"#;
    #[test]
    fn pr_is_bound_to_repository_branch_and_commit() {
        let c = Checkout::pull_request("owner/repo", 42, &parse(PR)).unwrap();
        assert_eq!(c.clone_url, "https://github.com/owner/repo.git");
        assert_eq!(c.checkout_branch, "fix/one");
        assert_eq!(c.work_branch, c.checkout_branch);
        assert_eq!(c.base_branch, "main");
        assert_eq!(c.head_sha, "a".repeat(40));
        assert_eq!(
            Checkout::pull_request("owner/repo", 43, &parse(PR)),
            Err(Error::Invalid)
        );
        assert_eq!(
            Checkout::pull_request(
                "owner/repo",
                42,
                &parse(&PR.replacen("owner/repo", "fork/repo", 1))
            ),
            Err(Error::Fork)
        );
        assert_eq!(
            Checkout::pull_request(
                "owner/repo",
                42,
                &parse(&PR.replace("\"merged\":false", "\"merged\":true"))
            ),
            Err(Error::Closed)
        );
    }
    #[test]
    fn issue_uses_default_branch_and_deterministic_work_branch() {
        let repo = parse(r#"{"full_name":"owner/repo","default_branch":"release/v1"}"#);
        let issue = parse(
            r#"{"number":42,"title":"Fix parser","body":"Preserve unicode: café\nHandle errors.","state":"open"}"#,
        );
        let reference = parse(
            r#"{"ref":"refs/heads/release/v1","object":{"type":"commit","sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}"#,
        );
        let c = Checkout::issue("owner/repo", 42, &repo, &issue, &reference).unwrap();
        assert_eq!(c.work_branch, "codetether/issue-42");
        assert_eq!(c.checkout_branch, "release/v1");
        assert!(!c.pull_request);
        assert!(Checkout::issue("other/repo", 42, &repo, &issue, &reference).is_err());
        let wrong = parse(
            r#"{"ref":"refs/heads/main","object":{"type":"commit","sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}"#,
        );
        assert!(Checkout::issue("owner/repo", 42, &repo, &issue, &wrong).is_err());
    }
    #[test]
    fn preserves_descriptions_and_rejects_invalid_text() {
        let c = Checkout::pull_request("owner/repo", 42, &parse(PR)).unwrap();
        assert_eq!(c.title, "Fix parser");
        assert_eq!(c.description, "Preserve unicode: café\nHandle errors.");
        let mut row = parse(PR);
        row.insert("body".into(), Value::Null);
        assert_eq!(
            Checkout::pull_request("owner/repo", 42, &row)
                .unwrap()
                .description,
            ""
        );
        row.insert("body".into(), Value::String("x".repeat(256 * 1024 + 1)));
        assert_eq!(
            Checkout::pull_request("owner/repo", 42, &row),
            Err(Error::Invalid)
        );
        row.insert("body".into(), Value::String("bad\0text".into()));
        assert_eq!(
            Checkout::pull_request("owner/repo", 42, &row),
            Err(Error::Invalid)
        );
        row.insert("body".into(), Value::Null);
        row.remove("title");
        assert_eq!(
            Checkout::pull_request("owner/repo", 42, &row),
            Err(Error::Invalid)
        );
    }
    #[test]
    fn rejects_unsafe_refs_and_incomplete_snapshots() {
        for invalid in [
            "",
            "--upload-pack=evil",
            "a..b",
            ".hidden",
            "a/.hidden",
            "a.lock",
            "a//b",
            "a/",
            "a@{b",
            "a b",
            "a:b",
            "a\\b",
        ] {
            assert!(branch(invalid).is_err(), "{invalid}");
        }
        for invalid in [
            "../repo",
            "owner/repo/extra",
            "owner/repo?x",
            "owner%2frepo",
        ] {
            assert!(repository(invalid).is_err());
        }
        assert!(Checkout::pull_request("owner/repo", 42, &parse("{}")).is_err());
        assert!(
            Checkout::pull_request(
                "owner/repo",
                42,
                &parse(&PR.replace(&"a".repeat(40), "HEAD"))
            )
            .is_err()
        );
    }
}
