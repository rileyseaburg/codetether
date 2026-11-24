//! First-party Forgejo agent-task creation. Callers persist intent before sending.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    OutcomeUnknown,
}
#[derive(Clone, Copy)]
pub enum Operation {
    Fix,
    Review,
    ReviewRemediation,
}
pub struct Create<'a> {
    pub operation: Operation,
    pub prompt: &'a str,
    pub idempotency_key: &'a str,
    pub issue: u64,
    pub pull_request: u64,
    pub head_sha: &'a str,
    pub actor: &'a str,
    pub comment: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Created {
    pub id: u64,
    pub html_url: String,
}
pub struct Client {
    http: LocalClient,
    path: String,
    repository: String,
}
impl Client {
    /// Only an explicitly configured loopback Forgejo frontend or TLS gateway.
    /// Neither webhook data nor the returned display URL supplies the destination.
    pub fn new(address: SocketAddr, repository: &str, token: &str) -> Result<Self, Error> {
        super::owner_identity::identities(repository, 1, &"0".repeat(40))
            .map_err(|_| Error::Invalid)?;
        let (owner, repo) = repository.split_once('/').ok_or(Error::Invalid)?;
        Ok(Self {
            repository: repository.into(),
            http: LocalClient::new(address, Duration::from_secs(30))
                .map_err(|_| Error::Invalid)?
                .with_token(token)
                .map_err(|_| Error::Invalid)?,
            path: format!(
                "/api/v1/repos/{}/{}/agent/tasks",
                super::client::segment(owner),
                super::client::segment(repo)
            ),
        })
    }
    /// One attempt only. A lost/malformed response leaves the outcome unknown;
    /// retry the exact persisted payload/key, never generate a new key on error.
    pub fn create(
        &self,
        request: &Create<'_>,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Created, Error> {
        self.post(request.payload()?, &mut authorize)
    }
    /// Caller must persist this exact payload and verify the author/session
    /// claims before authorizing creation. This method never verifies provenance.
    pub fn create_remediation(
        &self,
        request: &super::remediation::Request,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Created, Error> {
        if request.repository() != self.repository {
            return Err(Error::Invalid);
        }
        self.post(request.creation_payload(), authorize)
    }
    fn post(
        &self,
        payload: Value,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Created, Error> {
        let encoded = json::encode(&payload);
        // Match the local HTTP transport limit before any external attempt.
        if encoded.len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        authorize()?;
        let response = self
            .http
            .post_json(&self.path, encoded.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if !matches!(response.status, 200 | 201) {
            return Err(Error::OutcomeUnknown);
        }
        let Value::Object(receipt) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::OutcomeUnknown)?)
                .map_err(|_| Error::OutcomeUnknown)?
        else {
            return Err(Error::OutcomeUnknown);
        };
        let id = receipt
            .get("id")
            .and_then(super::client::number)
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::OutcomeUnknown)?;
        let Some(Value::String(url)) = receipt.get("html_url") else {
            return Err(Error::OutcomeUnknown);
        };
        if url.is_empty()
            || url.len() > 8192
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
            || !(url.starts_with("https://") || url.starts_with("http://"))
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(Created {
            id,
            html_url: url.clone(),
        })
    }
}
impl Create<'_> {
    pub(crate) fn payload(&self) -> Result<Value, Error> {
        if self.issue == 0
            || [self.issue, self.pull_request, self.comment]
                .iter()
                .any(|n| *n > i64::MAX as u64)
            || self.prompt.is_empty()
            || self.prompt.len() > 256 * 1024
            || self.prompt.contains('\0')
            || self.idempotency_key.is_empty()
            || self.idempotency_key.len() > 512
            || self.idempotency_key.chars().any(char::is_control)
            || self.actor.len() > 255
            || self.actor.chars().any(char::is_control)
            || (!self.head_sha.is_empty()
                && (!matches!(self.head_sha.len(), 40 | 64)
                    || !self.head_sha.bytes().all(|b| b.is_ascii_hexdigit())))
        {
            return Err(Error::Invalid);
        }
        Ok(Value::Object(Object::from([
            (
                "operation".into(),
                Value::String(
                    match self.operation {
                        Operation::Fix => "fix",
                        Operation::Review => "review",
                        Operation::ReviewRemediation => "review-remediation",
                    }
                    .into(),
                ),
            ),
            ("prompt".into(), Value::String(self.prompt.into())),
            (
                "idempotency_key".into(),
                Value::String(self.idempotency_key.into()),
            ),
            ("issue_index".into(), self.issue.into()),
            ("pull_request_index".into(), self.pull_request.into()),
            ("head_sha".into(), Value::String(self.head_sha.into())),
            (
                "metadata".into(),
                Value::Object(Object::from([
                    ("source".into(), Value::String("forgejo-agent".into())),
                    (
                        "trigger_actor_login".into(),
                        Value::String(self.actor.into()),
                    ),
                    ("comment_id".into(), self.comment.into()),
                ])),
            ),
        ])))
    }
}
