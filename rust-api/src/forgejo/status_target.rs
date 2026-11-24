//! Resolve signed failed-status intent using a fixed, independently configured repository.
use super::status_event::Event;
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{collections::BTreeSet, net::SocketAddr, time::Duration};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Ambiguous,
    Changed,
    Limit,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    pub number: u64,
    pub head: String,
    pub branch: String,
}
pub struct Client {
    http: LocalClient,
    repository: String,
    path: String,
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
            repository: repository.into(),
            path: format!(
                "/api/v1/repos/{}/{}/pulls",
                super::client::segment(owner),
                super::client::segment(repo)
            ),
        })
    }
    fn get(
        &self,
        path: &str,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Value, Error> {
        authorize()?;
        let result = self.http.get_json(path).map_err(|_| Error::Unavailable)?;
        authorize()?;
        if result.status != 200 {
            return Err(Error::Unavailable);
        }
        json::parse(std::str::from_utf8(&result.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)
    }
    /// Search all bounded pages before selecting a unique PR, then re-fetch it.
    /// This snapshot is not admission authority: callers must revalidate at dispatch.
    pub fn resolve(
        &self,
        event: &Event,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<Target>, Error> {
        self.resolve_head(event.repository(), event.head(), authorize)
    }
    /// Resolve a head loaded from an authorized durable receipt after restart.
    /// The repository must still match this client's configured destination.
    pub fn resolve_head(
        &self,
        repository: &str,
        expected_head: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<Target>, Error> {
        if repository != self.repository {
            return Err(Error::Forbidden);
        }
        if !matches!(expected_head.len(), 40 | 64)
            || !expected_head.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::Invalid);
        }
        let mut candidate = None;
        let mut seen = BTreeSet::new();
        for page in 1..=20 {
            let Value::Array(rows) = self.get(
                &format!("{}?state=open&limit=50&page={page}", self.path),
                &mut authorize,
            )?
            else {
                return Err(Error::Invalid);
            };
            if rows.len() > 50 {
                return Err(Error::Limit);
            }
            for row in &rows {
                let row = object(row)?;
                let number = number(row)?;
                if !seen.insert(number) {
                    return Err(Error::Changed);
                }
                if !open(row)? {
                    continue;
                }
                let head = object(row.get("head").ok_or(Error::Invalid)?)?;
                if !text(head, "sha", 64)?.eq_ignore_ascii_case(expected_head) {
                    continue;
                }
                if candidate.replace(number).is_some() {
                    return Err(Error::Ambiguous);
                }
            }
            if rows.len() < 50 {
                let Some(number) = candidate else {
                    return Ok(None);
                };
                let current = self.get(&format!("{}/{number}", self.path), &mut authorize)?;
                let row = object(&current)?;
                if self::number(row)? != number || !open(row)? {
                    return Err(Error::Changed);
                }
                let head = object(row.get("head").ok_or(Error::Invalid)?)?;
                if !text(head, "sha", 64)?.eq_ignore_ascii_case(expected_head) {
                    return Err(Error::Changed);
                }
                match row.get("mergeable") {
                    Some(Value::Bool(false)) => return Err(Error::Changed),
                    None | Some(Value::Null | Value::Bool(true)) => (),
                    _ => return Err(Error::Invalid),
                }
                let branch = text(head, "ref", 1024)?;
                if branch.is_empty() {
                    return Err(Error::Invalid);
                }
                return Ok(Some(Target {
                    number,
                    head: expected_head.to_ascii_lowercase(),
                    branch: branch.into(),
                }));
            }
        }
        Err(Error::Limit)
    }
}
fn object(value: &Value) -> Result<&Object, Error> {
    if let Value::Object(o) = value {
        Ok(o)
    } else {
        Err(Error::Invalid)
    }
}
fn text<'a>(row: &'a Object, key: &str, max: usize) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(s)) if s.len() <= max && !s.chars().any(char::is_control) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn number(row: &Object) -> Result<u64, Error> {
    if row
        .get("number")
        .zip(row.get("index"))
        .is_some_and(|(a, b)| a != b)
    {
        return Err(Error::Invalid);
    }
    row.get("number")
        .or_else(|| row.get("index"))
        .and_then(super::client::number)
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)
}
fn open(row: &Object) -> Result<bool, Error> {
    let state = text(row, "state", 32)?;
    if !matches!(state, "open" | "closed") {
        return Err(Error::Invalid);
    }
    let merged = match row.get("merged") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        _ => return Err(Error::Invalid),
    };
    Ok(state == "open" && !merged)
}
#[cfg(test)]
#[path = "status_target_tests.rs"]
mod tests;
