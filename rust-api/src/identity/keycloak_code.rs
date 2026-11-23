//! OIDC authorization-code exchange with an S256 proof bound to saved state.
use super::{
    keycloak_refresh::{self, Candidate, Error},
    keycloak_revocation::Client,
};
use crate::{
    http::client::LocalClient,
    json::{self, Value},
};
use std::time::Instant;
/// Values must come from the server's saved authorization transaction. Never
/// reconstruct expected_challenge or redirect_uri from untrusted callback data.
pub struct Transaction<'a> {
    pub redirect_uri: &'a str,
    pub expected_challenge: &'a str,
}
/// Contains unverified credentials, not an authenticated identity.
pub struct Response {
    tokens: Candidate,
    id_token: String,
}
impl Response {
    pub fn tokens(&self) -> &Candidate {
        &self.tokens
    }
    pub fn id_token(&self) -> Result<&str, Error> {
        self.tokens.remaining()?;
        Ok(&self.id_token)
    }
}
/// RFC 7636 S256, without base64 padding. Only RFC-valid verifiers are accepted.
pub fn challenge(verifier: &str) -> Result<String, Error> {
    if !(43..=128).contains(&verifier.len())
        || !verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
    {
        return Err(Error::Invalid);
    }
    Ok(
        crate::base64::encode(&crate::hash::sha256(verifier.as_bytes()))
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_"),
    )
}
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn valid(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}
pub fn exchange(
    gateway: &LocalClient,
    client: Client<'_>,
    saved: Transaction<'_>,
    code: &str,
    verifier: &str,
    authorize: impl FnOnce() -> bool,
) -> Result<Response, Error> {
    if !crate::keycloak_admin::valid_realm(client.realm)
        || !valid(client.client_id, 1024)
        || client.secret.is_some_and(|s| !valid(s, 4096))
        || !valid(code, 65536)
    {
        return Err(Error::Invalid);
    }
    let Some(uri) = saved.redirect_uri.strip_prefix("https://") else {
        return Err(Error::Invalid);
    };
    if !valid(saved.redirect_uri, 4096)
        || saved.redirect_uri.bytes().any(|b| b.is_ascii_whitespace())
        || uri
            .split('/')
            .next()
            .is_none_or(|host| host.is_empty() || host.contains('@') || host.contains('?'))
        || uri.contains('#')
    {
        return Err(Error::Invalid);
    }
    if challenge(verifier)? != saved.expected_challenge {
        return Err(Error::Forbidden);
    }
    let mut body = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}&code_verifier={}&client_id={}",
        encode(code),
        encode(saved.redirect_uri),
        encode(verifier),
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
    let tokens = keycloak_refresh::parse_candidate(&response.body, started, None)?;
    let Value::Object(value) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::InvalidResponse)?)
            .map_err(|_| Error::InvalidResponse)?
    else {
        return Err(Error::InvalidResponse);
    };
    let Some(Value::String(id_token)) = value.get("id_token") else {
        return Err(Error::InvalidResponse);
    };
    if !valid(id_token, 65536) || id_token.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(Error::InvalidResponse);
    }
    Ok(Response {
        tokens,
        id_token: id_token.clone(),
    })
}
