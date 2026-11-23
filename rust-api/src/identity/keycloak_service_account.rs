//! Client-credentials exchange through an explicitly configured Keycloak TLS
//! gateway. Tokens are private, short lived, and never automatically refreshed.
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
    Unavailable,
    Expired,
}
/// Credentials intentionally implement neither Debug nor serialization.
pub struct Account<'a> {
    pub realm: &'a str,
    pub client_id: &'a str,
    pub secret: &'a str,
}
pub struct Token {
    bearer: String,
    deadline: Instant,
}
impl Token {
    fn parse(bytes: &[u8], started: Instant) -> Result<Self, Error> {
        if bytes.len() > 65536 {
            return Err(Error::Unavailable);
        }
        let Value::Object(value) =
            json::parse(std::str::from_utf8(bytes).map_err(|_| Error::Unavailable)?)
                .map_err(|_| Error::Unavailable)?
        else {
            return Err(Error::Unavailable);
        };
        let Some(Value::String(kind)) = value.get("token_type") else {
            return Err(Error::Unavailable);
        };
        if !kind.eq_ignore_ascii_case("Bearer") {
            return Err(Error::Unavailable);
        }
        let Some(Value::String(bearer)) = value.get("access_token") else {
            return Err(Error::Unavailable);
        };
        let Some(Value::Number(expires)) = value.get("expires_in") else {
            return Err(Error::Unavailable);
        };
        let ttl = expires
            .as_str()
            .parse::<u64>()
            .map_err(|_| Error::Unavailable)?;
        if !(31..=86400).contains(&ttl) {
            return Err(Error::Expired);
        }
        LocalClient::new(
            "127.0.0.1:1".parse().map_err(|_| Error::Invalid)?,
            Duration::from_secs(1),
        )
        .map_err(|_| Error::Invalid)?
        .with_bearer(bearer)
        .map_err(|_| Error::Unavailable)?;
        let token = Self {
            bearer: bearer.clone(),
            deadline: started
                .checked_add(Duration::from_secs(ttl))
                .ok_or(Error::Expired)?,
        };
        token.bearer()?;
        Ok(token)
    }
    /// Recheck before each outbound request, including requests on a previously
    /// cloned LocalClient. Thirty seconds are reserved for skew and transit.
    pub fn is_valid(&self) -> bool {
        self.deadline.saturating_duration_since(Instant::now()) > Duration::from_secs(30)
    }
    pub fn bearer(&self) -> Result<&str, Error> {
        if self.is_valid() {
            Ok(&self.bearer)
        } else {
            Err(Error::Expired)
        }
    }
    pub fn client(&self, gateway: &LocalClient) -> Result<LocalClient, Error> {
        gateway
            .clone()
            .with_bearer(self.bearer()?)
            .map_err(|_| Error::Unavailable)
    }
}
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
/// Account secrets are supplied by the operator's secret store. The callback
/// authorizes both issuance and release of the credential; no password grant
/// or cached fallback is attempted. Expiry starts before the network request.
pub fn exchange(
    gateway: &LocalClient,
    account: Account<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Token, Error> {
    if account.realm.is_empty()
        || account.realm.len() > 255
        || matches!(account.realm, "." | "..")
        || !account
            .realm
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        || account.client_id.is_empty()
        || account.client_id.len() > 255
        || account.client_id.chars().any(char::is_control)
        || account.secret.is_empty()
        || account.secret.len() > 4096
        || account.secret.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    let path = format!("/realms/{}/protocol/openid-connect/token", account.realm);
    let body = format!(
        "grant_type=client_credentials&client_id={}&client_secret={}",
        encode(account.client_id),
        encode(account.secret)
    );
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let started = Instant::now();
    let response = gateway
        .post_oauth_form(&path, body.as_bytes())
        .map_err(|_| Error::Unavailable)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    if response.status != 200 {
        return Err(match response.status {
            400 | 401 | 403 => Error::Rejected(response.status),
            _ => Error::Unavailable,
        });
    }
    Token::parse(&response.body, started)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expiry_and_response_validation_never_release_stale_credentials() {
        let body = br#"{"access_token":"synthetic-token","token_type":"Bearer","expires_in":300}"#;
        assert_eq!(
            Token::parse(body, Instant::now())
                .unwrap()
                .bearer()
                .unwrap(),
            "synthetic-token"
        );
        assert!(matches!(
            Token::parse(body, Instant::now() - Duration::from_secs(280)),
            Err(Error::Expired)
        ));
        for invalid in [
            r#"{"access_token":"bad\r\nheader","token_type":"Bearer","expires_in":300}"#,
            r#"{"access_token":"token","token_type":"MAC","expires_in":300}"#,
            r#"{"access_token":"token","token_type":"Bearer","expires_in":"300"}"#,
            r#"{"access_token":"token","token_type":"Bearer","expires_in":1.5}"#,
        ] {
            assert!(Token::parse(invalid.as_bytes(), Instant::now()).is_err());
        }
        let expired = Token {
            bearer: "hidden".into(),
            deadline: Instant::now(),
        };
        assert!(!expired.is_valid());
        assert_eq!(expired.bearer(), Err(Error::Expired));
    }
}
