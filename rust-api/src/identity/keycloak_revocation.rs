//! RFC 7009 token revocation through a pinned, operator-owned Keycloak TLS gateway.
use crate::http::client::LocalClient;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Rejected(u16),
    OutcomeUnknown,
}
/// Kept out of Debug and serialization; client_secret_post must be enabled for
/// confidential clients. Public clients omit the secret.
pub struct Client<'a> {
    pub realm: &'a str,
    pub client_id: &'a str,
    pub secret: Option<&'a str>,
}
#[derive(Clone, Copy)]
pub enum TokenType {
    Access,
    Refresh,
}
/// The server acknowledged the revocation request. RFC 7009 deliberately gives
/// the same result for an already-invalid token; this is not proof it existed.
pub struct Accepted;

pub fn revoke(
    gateway: &LocalClient,
    client: Client<'_>,
    token: &str,
    kind: TokenType,
    authorize: impl FnOnce() -> bool,
) -> Result<Accepted, Error> {
    fn valid(value: &str, limit: usize) -> bool {
        !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
    }
    if !crate::keycloak_admin::valid_realm(client.realm)
        || !valid(client.client_id, 1024)
        || client.secret.is_some_and(|s| !valid(s, 4096))
        || !valid(token, 65536)
    {
        return Err(Error::Invalid);
    }
    let mut body = format!(
        "token={}&token_type_hint={}&client_id={}",
        encode(token),
        match kind {
            TokenType::Access => "access_token",
            TokenType::Refresh => "refresh_token",
        },
        encode(client.client_id),
    );
    if let Some(secret) = client.secret {
        body.push_str("&client_secret=");
        body.push_str(&encode(secret));
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let response = gateway
        .post_oauth_form(
            &format!("/realms/{}/protocol/openid-connect/revoke", client.realm),
            body.as_bytes(),
        )
        .map_err(|_| Error::OutcomeUnknown)?;
    match response.status {
        200 => Ok(Accepted),
        400..=499 => Err(Error::Rejected(response.status)),
        _ => Err(Error::OutcomeUnknown),
    }
}
fn encode(value: &str) -> String {
    let mut result = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            result.push(char::from(byte));
        } else {
            result.push_str(&format!("%{byte:02X}"));
        }
    }
    result
}
