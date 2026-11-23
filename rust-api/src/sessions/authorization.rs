//! Short-lived, browser-bound OIDC authorization transactions in Redis.
use crate::{
    identity::keycloak_code,
    json::{self, Object, Value},
    redis::{Client, Reply},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unavailable,
    Missing,
    Collision,
}
pub struct Config<'a> {
    pub issuer: &'a str,
    pub realm: &'a str,
    pub client_id: &'a str,
    pub redirect_uri: &'a str,
}
/// Secret binding belongs in a Secure, HttpOnly, SameSite cookie, never in the
/// authorization URL. State, nonce and challenge are authorization parameters.
pub struct Pending {
    pub state: String,
    pub binding: String,
    pub nonce: String,
    pub challenge: String,
}
/// Returned only after the matching binding atomically consumes the transaction.
/// This does not authenticate the user or validate a provider ID token.
pub struct Consumed {
    pub issuer: String,
    pub realm: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub nonce: String,
    pub verifier: String,
}
pub struct Store {
    client: Client,
}
const CONSUME: &[u8] = br#"
local raw=redis.call('GET',KEYS[1])
if not raw then return false end
local record=cjson.decode(raw)
if record.binding_hash ~= ARGV[1] then return false end
redis.call('DEL',KEYS[1])
return raw
"#;
impl Store {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
    pub fn begin(&self, config: Config<'_>) -> Result<Pending, Error> {
        if !https(config.issuer)
            || config.issuer.contains('?')
            || !https(config.redirect_uri)
            || !crate::keycloak_admin::valid_realm(config.realm)
            || !config
                .issuer
                .ends_with(&format!("/realms/{}", config.realm))
            || config.client_id.is_empty()
            || config.client_id.len() > 1024
            || config.client_id.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let state = random()?;
        let binding = random()?;
        let nonce = random()?;
        let verifier = random()?;
        let challenge = keycloak_code::challenge(&verifier).map_err(|_| Error::Invalid)?;
        let data = Object::from([
            ("issuer".into(), Value::String(config.issuer.into())),
            ("realm".into(), Value::String(config.realm.into())),
            ("client_id".into(), Value::String(config.client_id.into())),
            (
                "redirect_uri".into(),
                Value::String(config.redirect_uri.into()),
            ),
            ("nonce".into(), Value::String(nonce.clone())),
            ("verifier".into(), Value::String(verifier)),
            ("binding_hash".into(), Value::String(digest(&binding))),
        ]);
        let raw = json::encode(&Value::Object(data));
        match self
            .client
            .command(&[
                b"SET",
                key(&state).as_bytes(),
                raw.as_bytes(),
                b"NX",
                b"EX",
                b"600",
            ])
            .map_err(|_| Error::Unavailable)?
        {
            Reply::Simple(ok) if ok == b"OK" => Ok(Pending {
                state,
                binding,
                nonce,
                challenge,
            }),
            Reply::Bulk(None) => Err(Error::Collision),
            _ => Err(Error::Unavailable),
        }
    }
    pub fn consume(&self, state: &str, binding: &str) -> Result<Consumed, Error> {
        if !token(state) || !token(binding) {
            return Err(Error::Invalid);
        }
        let reply = self
            .client
            .command(&[
                b"EVAL",
                CONSUME,
                b"1",
                key(state).as_bytes(),
                digest(binding).as_bytes(),
            ])
            .map_err(|_| Error::Unavailable)?;
        let raw = match reply {
            Reply::Bulk(Some(raw)) => raw,
            Reply::Bulk(None) => return Err(Error::Missing),
            _ => return Err(Error::Unavailable),
        };
        if raw.len() > 16384 {
            return Err(Error::Invalid);
        }
        let Value::Object(value) =
            json::parse(std::str::from_utf8(&raw).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        if value.len() != 7 {
            return Err(Error::Invalid);
        }
        let text = |key| match value.get(key) {
            Some(Value::String(s)) => Ok(s.clone()),
            _ => Err(Error::Invalid),
        };
        let record = Consumed {
            issuer: text("issuer")?,
            realm: text("realm")?,
            client_id: text("client_id")?,
            redirect_uri: text("redirect_uri")?,
            nonce: text("nonce")?,
            verifier: text("verifier")?,
        };
        if text("binding_hash")? != digest(binding)
            || !https(&record.issuer)
            || record.issuer.contains('?')
            || !https(&record.redirect_uri)
            || !crate::keycloak_admin::valid_realm(&record.realm)
            || !record
                .issuer
                .ends_with(&format!("/realms/{}", record.realm))
            || record.client_id.is_empty()
            || record.client_id.len() > 1024
            || record.client_id.chars().any(char::is_control)
            || !token(&record.nonce)
            || !token(&record.verifier)
        {
            return Err(Error::Invalid);
        }
        Ok(record)
    }
}
fn https(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    s.len() <= 4096
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        && !host.is_empty()
        && !host.contains(['@', '?', '#'])
        && !s.contains('#')
}
fn token(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}
fn digest(s: &str) -> String {
    crate::hash::sha256(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn key(state: &str) -> String {
    format!("ct:oidc:state:{}", digest(state))
}
fn random() -> Result<String, Error> {
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(|_| Error::Unavailable)?;
        Ok(crate::base64::encode(&bytes)
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_"))
    }
    #[cfg(not(unix))]
    {
        Err(Error::Unavailable)
    }
}
