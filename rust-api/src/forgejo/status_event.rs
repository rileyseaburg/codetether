//! Authenticated failed-status intent; repository routing and PR resolution are separate.
use super::webhook::{self, Error};
use crate::{
    github::mention::Mentions,
    http::Request,
    json::{self, Object, Value},
};

#[derive(Debug)]
pub struct Event {
    repository: String,
    head: String,
    context: String,
    state: String,
    description: String,
    target_url: String,
    digest: String,
}
impl Event {
    pub fn repository(&self) -> &str {
        &self.repository
    }
    pub fn head(&self) -> &str {
        &self.head
    }
    pub fn context(&self) -> &str {
        &self.context
    }
    pub fn state(&self) -> &str {
        &self.state
    }
    pub fn description(&self) -> &str {
        &self.description
    }
    /// Untrusted diagnostic text, never an endpoint to fetch.
    pub fn target_url(&self) -> &str {
        &self.target_url
    }
    pub fn digest(&self) -> &str {
        &self.digest
    }
}
fn text<'a>(row: &'a Object, name: &str, max: usize) -> Result<&'a str, Error> {
    match row.get(name) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(s)) if s.len() <= max && !s.contains('\0') => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn component(s: &str) -> bool {
    !s.is_empty()
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
/// Verify exact webhook bytes before extracting a failed CI status.
/// The caller must independently opt in the repository, authorize its workspace,
/// and resolve exactly one current open PR at this head before dispatching work.
/// No URL or credential from the webhook becomes execution configuration.
pub fn verify(request: &Request, secret: &[u8], bots: &Mentions) -> Result<Option<Event>, Error> {
    webhook::verify_signature(request, secret)?;
    if webhook::header(request, &["x-forgejo-event", "x-gitea-event"])? != "status" {
        return Ok(None);
    }
    let Value::Object(root) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    let state = text(&root, "state", 32)?;
    let state = if state.is_empty() {
        text(&root, "status", 32)?
    } else {
        state
    }
    .to_ascii_lowercase();
    if !matches!(state.as_str(), "failure" | "error" | "warning") {
        return Ok(None);
    }
    let context = text(&root, "context", 1024)?;
    let normalized: String = context
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if normalized.starts_with("codetether/")
        || normalized.starts_with("codetetherprreview")
        || normalized.starts_with("codetetherreview")
    {
        return Ok(None);
    }
    if let Some(sender) = root.get("sender").filter(|v| **v != Value::Null) {
        let Value::Object(sender) = sender else {
            return Err(Error::Invalid);
        };
        for key in ["login", "username"] {
            let login = text(sender, key, 255)?;
            if !login.is_empty() && bots.is_alias(login) {
                return Ok(None);
            }
        }
    }
    let Some(Value::Object(repo)) = root.get("repository") else {
        return Err(Error::Invalid);
    };
    let repository = text(repo, "full_name", 255)?;
    let (owner, name) = repository.split_once('/').ok_or(Error::Invalid)?;
    if !component(owner) || !component(name) {
        return Err(Error::Invalid);
    }
    let head = text(&root, "sha", 64)?;
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    Ok(Some(Event {
        repository: repository.into(),
        head: head.to_ascii_lowercase(),
        context: if context.is_empty() {
            "unknown".into()
        } else {
            context.into()
        },
        state,
        description: text(&root, "description", 16 * 1024)?.into(),
        target_url: text(&root, "target_url", 8192)?.into(),
        digest: super::review_evidence::digest(&request.body),
    }))
}

#[cfg(test)]
#[path = "status_event_tests.rs"]
mod tests;
