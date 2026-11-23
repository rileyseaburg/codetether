//! Resolve the pinned repository inputs used by finite Job workspace preparation.
use super::{
    client::{Client, object, segment},
    publisher::Error,
};
use crate::json::{Object, Value};
pub struct Request<'a> {
    pub workspace: &'a str,
    pub branch: Option<&'a str>,
    pub head: Option<&'a str>,
    pub pr: Option<u64>,
}
fn text<'a>(o: &'a Object, k: &str) -> Result<&'a str, Error> {
    match o.get(k) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Unavailable),
    }
}
fn child<'a>(o: &'a Object, k: &str) -> Result<&'a Object, Error> {
    match o.get(k) {
        Some(Value::Object(s)) => Ok(s),
        _ => Err(Error::Unavailable),
    }
}
pub(super) fn branch(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 1024
        && !s.starts_with('-')
        && !s.ends_with(['.', '/'])
        && !s.contains("..")
        && !s.contains("//")
        && !s.contains("@{")
        && !s.ends_with(".lock")
        && !s
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[".contains(c))
}
impl Client {
    pub fn job_environment(
        &self,
        request: &Request<'_>,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Vec<Value>, Error> {
        if request.workspace.is_empty()
            || request.workspace.len() > 128
            || !request
                .workspace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || request.branch.is_some_and(|b| !branch(b))
            || request.head.is_some_and(|h| {
                !h.is_empty()
                    && (!matches!(h.len(), 40 | 64) || !h.bytes().all(|b| b.is_ascii_hexdigit()))
            })
        {
            return Err(Error::Invalid);
        }
        let (root, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        authorize()?;
        let repository = object(self.http.get_json(root).map_err(|_| Error::Unavailable)?)
            .map_err(|_| Error::Unavailable)?;
        authorize()?;
        if text(&repository, "full_name")? != self.repository() {
            return Err(Error::Unavailable);
        }
        let base = text(&repository, "default_branch")?;
        let url = text(&repository, "clone_url")?;
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .ok_or(Error::Unavailable)?;
        if !branch(base)
            || rest.is_empty()
            || rest.starts_with('/')
            || url.len() > 8192
            || url
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || "@?#".contains(c))
        {
            return Err(Error::Unavailable);
        }
        let mut source = base.to_owned();
        let mut target = request.branch.unwrap_or(base).to_owned();
        let mut head = request.head.unwrap_or("").to_owned();
        if let Some(number) = request.pr {
            let pr = self.pull_request_record(number, &mut authorize)?;
            authorize()?;
            if pr.get("number") != Some(&number.into())
                || text(&pr, "state")? != "open"
                || pr.get("merged").is_some_and(|v| v != &Value::Bool(false))
            {
                return Err(Error::Unavailable);
            }
            let actual = child(&pr, "head")?;
            if text(child(actual, "repo")?, "full_name")? != self.repository() {
                return Err(Error::Unavailable);
            }
            let sha = text(actual, "sha")?;
            if !matches!(sha.len(), 40 | 64)
                || !sha.bytes().all(|b| b.is_ascii_hexdigit())
                || (!head.is_empty() && !head.eq_ignore_ascii_case(sha))
            {
                return Err(Error::Unavailable);
            }
            source = text(actual, "ref")?.into();
            if !branch(&source) {
                return Err(Error::Unavailable);
            }
            target = source.clone();
            head = sha.to_ascii_lowercase();
        } else {
            authorize()?;
            let response = self
                .http
                .get_json(&format!("{root}/branches/{}", segment(&target)))
                .map_err(|_| Error::Unavailable)?;
            authorize()?;
            match response.status {
                404 => (),
                200 => {
                    let found = object(response).map_err(|_| Error::Unavailable)?;
                    if text(&found, "name")? != target {
                        return Err(Error::Unavailable);
                    }
                    source = target.clone();
                }
                _ => return Err(Error::Unavailable),
            }
        }
        Ok([
            ("JOB_WORKSPACE_ID", request.workspace),
            ("JOB_GIT_URL", url),
            ("JOB_GIT_BRANCH", &source),
            ("JOB_TARGET_BRANCH", &target),
            ("JOB_EXPECTED_HEAD", &head),
            ("JOB_BASE_BRANCH", base),
        ]
        .into_iter()
        .map(|(k, v)| {
            Value::Object(Object::from([
                ("name".into(), Value::String(k.into())),
                ("value".into(), Value::String(v.into())),
            ]))
        })
        .collect())
    }
}
