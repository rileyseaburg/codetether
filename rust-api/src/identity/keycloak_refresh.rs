//! Rotating refresh-token exchange through the configured Keycloak TLS gateway.
//! Returned credentials are untrusted until the caller verifies the access JWT.
use super::keycloak_revocation::Client;
use crate::{
    http::client::LocalClient,
    json::{self, Value},
};
use std::time::{Duration, Instant};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Rejected(u16),
    OutcomeUnknown,
    InvalidResponse,
    Expired,
}
/// No Debug or serialization: this contains bearer secrets, not an identity.
pub struct Candidate {
    access: String,
    refresh: String,
    deadline: Instant,
}
impl Candidate {
    pub fn remaining(&self) -> Result<Duration, Error> {
        self.check()?;
        Ok(self.deadline.saturating_duration_since(Instant::now()))
    }
    pub fn access_token(&self) -> Result<&str, Error> {
        self.check()?;
        Ok(&self.access)
    }
    pub fn refresh_token(&self) -> Result<&str, Error> {
        self.check()?;
        Ok(&self.refresh)
    }
    fn check(&self) -> Result<(), Error> {
        if Instant::now() >= self.deadline {
            Err(Error::Expired)
        } else {
            Ok(())
        }
    }
}
fn valid(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
/// This profile requires a new refresh token, even for confidential clients.
/// Enable refresh-token rotation/reuse detection in the Keycloak client policy.
/// No scope is requested, so this exchange cannot request a scope expansion.
pub fn exchange(
    gateway: &LocalClient,
    client: Client<'_>,
    refresh: &str,
    authorize: impl FnOnce() -> bool,
) -> Result<Candidate, Error> {
    if !crate::keycloak_admin::valid_realm(client.realm)
        || !valid(client.client_id, 1024)
        || client.secret.is_some_and(|s| !valid(s, 4096))
        || !valid(refresh, 65536)
    {
        return Err(Error::Invalid);
    }
    let mut body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        encode(refresh),
        encode(client.client_id)
    );
    if let Some(secret) = client.secret {
        body.push_str("&client_secret=");
        body.push_str(&encode(secret));
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let started = Instant::now();
    let response = gateway
        .post_oauth_form(
            &format!("/realms/{}/protocol/openid-connect/token", client.realm),
            body.as_bytes(),
        )
        .map_err(|_| Error::OutcomeUnknown)?;
    match response.status {
        200 => (),
        400..=499 => return Err(Error::Rejected(response.status)),
        _ => return Err(Error::OutcomeUnknown),
    }
    parse_candidate(&response.body, started, Some(refresh))
}
pub(super) fn parse_candidate(
    bytes: &[u8],
    started: Instant,
    previous: Option<&str>,
) -> Result<Candidate, Error> {
    if bytes.len() > 196608 {
        return Err(Error::InvalidResponse);
    }
    let Value::Object(value) =
        json::parse(std::str::from_utf8(bytes).map_err(|_| Error::InvalidResponse)?)
            .map_err(|_| Error::InvalidResponse)?
    else {
        return Err(Error::InvalidResponse);
    };
    let field = |key| match value.get(key) {
        Some(Value::String(s)) if valid(s, 65536) => Ok(s.as_str()),
        _ => Err(Error::InvalidResponse),
    };
    if !field("token_type")?.eq_ignore_ascii_case("bearer") {
        return Err(Error::InvalidResponse);
    }
    let access = field("access_token")?;
    let rotated = field("refresh_token")?;
    if previous == Some(rotated)
        || rotated == access
        || access.bytes().any(|b| b.is_ascii_whitespace())
        || rotated.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(Error::InvalidResponse);
    }
    let Some(Value::Number(seconds)) = value.get("expires_in") else {
        return Err(Error::InvalidResponse);
    };
    let seconds = seconds
        .as_str()
        .parse::<u64>()
        .map_err(|_| Error::InvalidResponse)?;
    if !(1..=86400).contains(&seconds) {
        return Err(Error::InvalidResponse);
    }
    let candidate = Candidate {
        access: access.into(),
        refresh: rotated.into(),
        deadline: started
            .checked_add(Duration::from_secs(seconds))
            .ok_or(Error::InvalidResponse)?,
    };
    candidate.check()?;
    Ok(candidate)
}
