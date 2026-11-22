use crate::json::{Object, Value};
use std::collections::BTreeSet;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Realm,
    Issuer,
    Audience,
    Expiration,
    NotYetValid,
}

pub fn allowed_audiences(configured: &str, client_id: &str) -> BTreeSet<String> {
    let mut allowed: BTreeSet<_> = configured
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if allowed.is_empty() && !client_id.is_empty() {
        allowed.insert(client_id.into());
    }
    allowed
}
fn valid_realm(realm: &str) -> bool {
    !realm.is_empty()
        && realm.len() <= 256
        && !matches!(realm, "." | "..")
        && realm
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
/// Public issuer is separate from the transport used to retrieve keys.
/// Realm names are restricted to a single unencoded URL path segment.
pub fn issuer_for_realm(configured: &str, transport: &str, realm: &str) -> Result<String, Error> {
    if !valid_realm(realm) {
        return Err(Error::Realm);
    }
    let configured = configured.trim_end_matches('/');
    if configured.is_empty() {
        return Ok(format!(
            "{}/realms/{realm}",
            transport.trim_end_matches('/')
        ));
    }
    if let Some((base, _)) = configured.rsplit_once("/realms/") {
        return Ok(format!("{base}/realms/{realm}"));
    }
    Ok(configured.into())
}
/// Preserve aud-or-azp binding for correctly typed Keycloak claims. Unlike the
/// Python helper, malformed audience types are never coerced into client IDs.
pub fn audience_allowed(claims: &Object, allowed: &BTreeSet<String>) -> Result<bool, Error> {
    let mut matches = false;
    match claims.get("aud") {
        None | Some(Value::Null) => {}
        Some(Value::String(aud)) => matches |= allowed.contains(aud),
        Some(Value::Array(auds)) => {
            for aud in auds {
                let Value::String(aud) = aud else {
                    return Err(Error::Audience);
                };
                matches |= allowed.contains(aud);
            }
        }
        _ => return Err(Error::Audience),
    }
    match claims.get("azp") {
        None | Some(Value::Null) => {}
        Some(Value::String(azp)) => matches |= allowed.contains(azp),
        _ => return Err(Error::Audience),
    }
    Ok(matches && !allowed.is_empty())
}

pub struct ClaimsPolicy {
    pub configured_issuer: String,
    pub transport_url: String,
    pub default_realm: String,
    pub audiences: BTreeSet<String>,
}
impl ClaimsPolicy {
    /// Use unverified issuer solely to select a realm under the configured
    /// issuer base. Never use the token's host as a key-retrieval destination.
    pub fn select_realm(&self, claims: &Object) -> Result<String, Error> {
        let Some(Value::String(issuer)) = claims.get("iss") else {
            return Err(Error::Issuer);
        };
        let default_issuer = issuer_for_realm(
            &self.configured_issuer,
            &self.transport_url,
            &self.default_realm,
        )?;
        let realm = if let Some((base, _)) = default_issuer.rsplit_once("/realms/") {
            issuer
                .strip_prefix(&format!("{base}/realms/"))
                .ok_or(Error::Issuer)?
                .to_owned()
        } else {
            self.default_realm.clone()
        };
        let expected = issuer_for_realm(&self.configured_issuer, &self.transport_url, &realm)?;
        if *issuer != expected {
            return Err(Error::Issuer);
        }
        Ok(realm)
    }
    /// Check claims policy AFTER successful cryptographic signature verification.
    /// Success alone never establishes authentication. Requires integer NumericDate
    /// claims and an explicit expiry; no implicit clock-skew allowance is applied.
    pub fn check_claims(&self, claims: &Object, now_seconds: i64) -> Result<String, Error> {
        let realm = self.select_realm(claims)?;
        if !audience_allowed(claims, &self.audiences)? {
            return Err(Error::Audience);
        }
        let expiry = integer_date(claims.get("exp")).ok_or(Error::Expiration)?;
        if expiry <= now_seconds {
            return Err(Error::Expiration);
        }
        if let Some(nbf) = claims.get("nbf") {
            let nbf = integer_date(Some(nbf)).ok_or(Error::NotYetValid)?;
            if nbf > now_seconds {
                return Err(Error::NotYetValid);
            }
        }
        Ok(realm)
    }
}
fn integer_date(value: Option<&Value>) -> Option<i64> {
    let Some(Value::Number(number)) = value else {
        return None;
    };
    number.as_str().parse().ok()
}
