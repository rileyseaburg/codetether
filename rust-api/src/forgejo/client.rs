//! Fixed-destination loopback transport for the repository agent-event API.
//! HTTPS and remote destination configuration are deliberately not inferred from tasks.
use super::{
    events::Event,
    publisher::{Error, Existing, Transport},
};
use crate::{
    http::client::{ClientResponse, LocalClient},
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};

pub struct Client {
    pub(super) http: LocalClient,
    pub(super) path: String,
    pub(super) task: u64,
    repository: String,
}
impl Client {
    pub fn address(&self) -> SocketAddr { self.http.address() }
    pub fn repository(&self) -> &str { &self.repository }
    /// The address must be loopback. No environment credentials or task-supplied URLs.
    pub fn new(
        address: SocketAddr,
        token: &str,
        repository: &str,
        task: u64,
    ) -> Result<Self, Error> {
        let mut parts = repository.split('/');
        let owner = parts.next().ok_or(Error::Invalid)?;
        let repo = parts.next().ok_or(Error::Invalid)?;
        if task == 0
            || parts.next().is_some()
            || [owner, repo].iter().any(|s| {
                s.is_empty()
                    || s.len() > 255
                    || matches!(*s, "." | "..")
                    || s.chars().any(char::is_control)
            })
        {
            return Err(Error::Invalid);
        }
        let http = LocalClient::new(address, Duration::from_secs(30))
            .map_err(|_| Error::Invalid)?
            .with_token(token)
            .map_err(|_| Error::Invalid)?;
        Ok(Self {
            http,
            task,
            repository: repository.into(),
            path: format!(
                "/api/v1/repos/{}/{}/agent/tasks/{task}/events",
                segment(owner),
                segment(repo)
            ),
        })
    }
}
impl Transport for Client {
    fn list(&mut self) -> Result<Vec<Existing>, Error> {
        let response = self
            .http
            .get_json(&self.path)
            .map_err(|_| Error::Unavailable)?;
        let object = object(response).map_err(|_| Error::Unavailable)?;
        let Some(Value::Array(events)) = object.get("events") else {
            return Err(Error::Unavailable);
        };
        // This endpoint's contract is a complete event set. Refuse a paginated
        // response rather than treating a partial list as authoritative.
        if events.len() > 100000
            || object
                .get("has_more")
                .is_some_and(|v| v != &Value::Bool(false))
            || object
                .get("next")
                .is_some_and(|v| v != &Value::Null && v != &Value::String(String::new()))
            || object
                .get("total_count")
                .is_some_and(|v| number(v) != Some(events.len() as u64))
        {
            return Err(Error::Unavailable);
        }
        events
            .iter()
            .map(|event| {
                let Value::Object(event) = event else {
                    return Err(Error::Unavailable);
                };
                let Some(Value::String(id)) = event.get("external_id") else {
                    return Err(Error::Unavailable);
                };
                let sequence = event
                    .get("sequence")
                    .and_then(number)
                    .filter(|n| *n > 0)
                    .ok_or(Error::Unavailable)?;
                if id.is_empty() || id.len() > 4096 {
                    return Err(Error::Unavailable);
                }
                Ok(Existing {
                    external_id: id.clone(),
                    sequence,
                })
            })
            .collect()
    }
    fn append(&mut self, sequence: u64, event: &Event) -> Result<(), Error> {
        if sequence == 0 {
            return Err(Error::Invalid);
        }
        let payload = Value::Object(Object::from([
            ("sequence".into(), Value::from(sequence)),
            (
                "external_id".into(),
                Value::String(event.external_id().into()),
            ),
            ("type".into(), Value::String(event.kind().into())),
            ("payload".into(), Value::Object(event.payload().clone())),
        ]));
        let body = json::encode(&payload);
        if body.len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        // A transport failure may happen after the remote commit. Never resend
        // here; the publisher's next attempt must relist first.
        let response = self
            .http
            .post_json(&self.path, body.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        let receipt = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if receipt.get("sequence").and_then(number) != Some(sequence)
            || receipt.get("id").and_then(number).is_none_or(|n| n == 0)
            || receipt
                .get("external_id")
                .is_some_and(|v| v != &Value::String(event.external_id().into()))
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}
pub(super) fn object(response: ClientResponse) -> Result<Object, ()> {
    if !(200..300).contains(&response.status) {
        return Err(());
    }
    let Value::Object(value) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    Ok(value)
}
pub(super) fn number(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_str().parse().ok(),
        _ => None,
    }
}
pub(super) fn segment(value: &str) -> String {
    let mut result = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            result.push(b as char)
        } else {
            result.push_str(&format!("%{b:02X}"))
        }
    }
    result
}
