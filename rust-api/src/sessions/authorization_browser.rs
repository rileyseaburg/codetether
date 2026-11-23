//! Browser transport for saved OIDC transactions. Token exchange and enrollment
//! must only follow a successful callback; this module does not log a user in.
use super::authorization::{Config, Consumed, Error, Store};
use crate::http::{Request, Response};
use std::collections::BTreeMap;
const COOKIE: &str = "__Host-codetether-oidc";

pub struct Callback {
    pub saved: Consumed,
    pub code: String,
}
/// The caller supplies trusted configuration and applies admission limits.
/// Serve through HTTPS on the same origin as the configured callback.
pub fn begin(store: &Store, config: Config<'_>) -> Result<Response, Error> {
    // This browser profile uses query response mode and owns the callback query.
    if config.redirect_uri.contains('?') || config.issuer.contains('?') {
        return Err(Error::Invalid);
    }
    // Check the largest possible Location before allocating a Redis transaction.
    let base = format!(
        "{}/protocol/openid-connect/auth?response_type=code&response_mode=query&scope=openid%20profile%20email&client_id={}&redirect_uri={}",
        config.issuer,
        encode(config.client_id),
        encode(config.redirect_uri)
    );
    if base.len() + 200 > 8192 {
        return Err(Error::Invalid);
    }
    let pending = store.begin(config)?;
    Ok(Response {
        status: 302,
        headers: vec![
            (
                "Location".into(),
                format!(
                    "{base}&state={}&nonce={}&code_challenge={}&code_challenge_method=S256",
                    pending.state, pending.nonce, pending.challenge
                ),
            ),
            (
                "Set-Cookie".into(),
                format!(
                    "{COOKIE}={}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=600",
                    pending.binding
                ),
            ),
            ("Cache-Control".into(), "no-store".into()),
            ("Referrer-Policy".into(), "no-referrer".into()),
        ],
        body: Vec::new(),
    })
}
/// Attach to every callback response, including failures. One browser login is
/// pending at a time; starting another deliberately replaces its binding.
pub fn clear_cookie(response: &mut Response) {
    response.headers.push((
        "Set-Cookie".into(),
        format!("{COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0"),
    ));
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
        .headers
        .push(("Referrer-Policy".into(), "no-referrer".into()));
}
/// Require the configured callback path, browser cookie, single-use state and
/// exact RFC 9207 issuer. No code is returned on a provider error or replay.
pub fn consume(store: &Store, config: Config<'_>, request: &Request) -> Result<Callback, Error> {
    let uri = config
        .redirect_uri
        .strip_prefix("https://")
        .ok_or(Error::Invalid)?;
    let path = uri.find('/').map_or("/", |i| &uri[i..]);
    if request.method != "GET"
        || request.path() != path
        || !request.body.is_empty()
        || request.target.len() > 16384
    {
        return Err(Error::Invalid);
    }
    let (_, query) = request.target.split_once('?').ok_or(Error::Invalid)?;
    let values = query_values(query)?;
    let get = |key: &str| values.get(key).map(String::as_str).ok_or(Error::Invalid);
    if get("iss")? != config.issuer {
        return Err(Error::Invalid);
    }
    let mut binding = None;
    for raw in request.header_values("cookie") {
        if raw.len() > 8192 {
            return Err(Error::Invalid);
        }
        let raw = std::str::from_utf8(raw).map_err(|_| Error::Invalid)?;
        for part in raw.split(';') {
            let Some((key, value)) = part.trim().split_once('=') else {
                continue;
            };
            if key == COOKIE && binding.replace(value).is_some() {
                return Err(Error::Invalid);
            }
        }
    }
    let saved = store.consume(get("state")?, binding.ok_or(Error::Missing)?)?;
    if saved.issuer != config.issuer
        || saved.realm != config.realm
        || saved.client_id != config.client_id
        || saved.redirect_uri != config.redirect_uri
    {
        return Err(Error::Invalid);
    }
    if values.contains_key("error") {
        return Err(Error::Invalid);
    }
    let code = get("code")?;
    if code.is_empty() || code.len() > 8192 || code.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(Callback {
        saved,
        code: code.into(),
    })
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
fn query_values(query: &str) -> Result<BTreeMap<String, String>, Error> {
    let mut values = BTreeMap::new();
    for (i, pair) in query.split('&').enumerate() {
        if i >= 16 {
            return Err(Error::Invalid);
        }
        let (key, value) = pair.split_once('=').ok_or(Error::Invalid)?;
        if values.insert(decode(key)?, decode(value)?).is_some() {
            return Err(Error::Invalid);
        }
    }
    Ok(values)
}
fn decode(s: &str) -> Result<String, Error> {
    let mut bytes = Vec::new();
    let mut input = s.bytes();
    while let Some(b) = input.next() {
        bytes.push(match b {
            b'+' => b' ',
            b'%' => {
                let a = char::from(input.next().ok_or(Error::Invalid)?)
                    .to_digit(16)
                    .ok_or(Error::Invalid)?;
                let b = char::from(input.next().ok_or(Error::Invalid)?)
                    .to_digit(16)
                    .ok_or(Error::Invalid)?;
                (a * 16 + b) as u8
            }
            _ => b,
        });
    }
    String::from_utf8(bytes).map_err(|_| Error::Invalid)
}
