//! OIDC authorization-code ID-token validation, separate from API bearer tokens.
use super::{Error as VerificationError, TrustedIssuer};
use crate::{
    identity::jwt,
    json::{Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub enum IdTokenError {
    Verification(VerificationError),
    Claims,
}
/// Authenticated ID-token claims. Application enrollment still must bind the
/// access token subject and resolve active user/tenant authority independently.
pub struct VerifiedIdToken {
    claims: Object,
    subject: String,
}
impl VerifiedIdToken {
    pub fn subject(&self) -> &str {
        &self.subject
    }
    pub fn claims(&self) -> &Object {
        &self.claims
    }
}
impl TrustedIssuer {
    /// `client_id` and `nonce` must come from trusted saved authorization state;
    /// `access_token` is the exact token returned in the same code exchange.
    pub fn verify_id(
        &self,
        compact: &str,
        now: i64,
        client_id: &str,
        nonce: &str,
        access_token: &str,
    ) -> Result<VerifiedIdToken, IdTokenError> {
        use IdTokenError::{Claims, Verification};
        if client_id.is_empty()
            || client_id.len() > 1024
            || nonce.is_empty()
            || nonce.len() > 256
            || access_token.is_empty()
            || access_token.len() > 65536
            || !access_token.is_ascii()
        {
            return Err(Claims);
        }
        if now >= self.keys_valid_until {
            return Err(Verification(VerificationError::KeysExpired));
        }
        if let Some(path) = &self.source {
            return Self::load_file(
                self.issuer.clone(),
                self.policy.default_realm.clone(),
                self.policy.audiences.clone(),
                path,
                self.keys_valid_until,
            )
            .map_err(Verification)?
            .verify_id(compact, now, client_id, nonce, access_token);
        }
        let token = jwt::UnverifiedToken::parse(compact)
            .map_err(|e| Verification(VerificationError::Token(e)))?;
        let key = token
            .select_key(&self.jwks)
            .map_err(|e| Verification(VerificationError::Token(e)))?;
        token
            .verify_signature(&key)
            .map_err(|e| Verification(VerificationError::Token(e)))?;
        let c = token.unverified_claims();
        if c.get("iss") != Some(&Value::String(self.issuer.clone()))
            || c.get("nonce") != Some(&Value::String(nonce.into()))
            || c.contains_key("cnf")
        {
            return Err(Claims);
        }
        if c.get("typ")
            .is_some_and(|typ| typ != &Value::String("ID".into()))
        {
            return Err(Claims);
        }
        let text = |name| match c.get(name) {
            Some(Value::String(s)) => Some(s.as_str()),
            _ => None,
        };
        let sub = text("sub")
            .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
            .ok_or(Claims)?;
        let aud = match c.get("aud") {
            Some(Value::String(s)) => vec![s.as_str()],
            Some(Value::Array(a)) if !a.is_empty() && a.len() <= 64 => a
                .iter()
                .map(|v| match v {
                    Value::String(s) => Ok(s.as_str()),
                    _ => Err(Claims),
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(Claims),
        };
        let unique: std::collections::BTreeSet<_> = aud.iter().copied().collect();
        if unique.len() != aud.len()
            || !unique.contains(client_id)
            || aud
                .iter()
                .any(|a| *a != client_id && !self.policy.audiences.contains(*a))
        {
            return Err(Claims);
        }
        if (aud.len() > 1 || c.contains_key("azp")) && text("azp") != Some(client_id) {
            return Err(Claims);
        }
        let date = |name| match c.get(name) {
            Some(Value::Number(n)) => n.as_str().parse::<i64>().ok(),
            _ => None,
        };
        let issued = date("iat").ok_or(Claims)?;
        let expires = date("exp").ok_or(Claims)?;
        if issued > now
            || expires <= now
            || expires <= issued
            || c.contains_key("nbf") && date("nbf").is_none_or(|n| n > now)
        {
            return Err(Claims);
        }
        if let Some(hash) = c.get("at_hash") {
            let expected =
                crate::base64::encode(&crate::hash::sha256(access_token.as_bytes())[..16])
                    .trim_end_matches('=')
                    .replace('+', "-")
                    .replace('/', "_");
            if hash != &Value::String(expected) {
                return Err(Claims);
            }
        }
        Ok(VerifiedIdToken {
            claims: c.clone(),
            subject: sub.into(),
        })
    }
}
