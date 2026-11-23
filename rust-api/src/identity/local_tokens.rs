//! Explicitly typed local access tokens; never accept external issuer keys.
use crate::{
    hash::hmac,
    json::{self, Object, Value},
};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Invalid,
}
pub struct Tokens {
    secret: Vec<u8>,
    lifetime: u64,
}
pub struct Claims {
    pub subject: String,
    pub expires: u64,
}
const ISSUER: &str = "urn:codetether:local";
const AUDIENCE: &str = "urn:codetether:api";
const HEADER: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6ImNvZGV0ZXRoZXItYWNjZXNzK2p3dCJ9";
impl Tokens {
    pub fn new(secret: &[u8], hours: u64) -> Result<Self, Error> {
        if secret.len() < 32 || secret.len() > 4096 || !(1..=168).contains(&hours) {
            return Err(Error::Configuration);
        }
        Ok(Self {
            secret: secret.to_vec(),
            lifetime: hours * 3600,
        })
    }
    pub fn from_env() -> Result<Option<Self>, Error> {
        let secret = match std::env::var("JWT_SECRET") {
            Ok(s) => s,
            Err(std::env::VarError::NotPresent) => return Ok(None),
            Err(_) => return Err(Error::Configuration),
        };
        let hours = match std::env::var("JWT_EXPIRATION_HOURS") {
            Ok(s) => s.parse().map_err(|_| Error::Configuration)?,
            Err(std::env::VarError::NotPresent) => 24,
            Err(_) => return Err(Error::Configuration),
        };
        Self::new(secret.as_bytes(), hours).map(Some)
    }
    pub fn issue(&self, subject: &str, email: &str, now: u64) -> Result<(String, u64), Error> {
        if subject.is_empty() || subject.len() > 512 || email.len() > 254 {
            return Err(Error::Invalid);
        }
        let expires = now.checked_add(self.lifetime).ok_or(Error::Invalid)?;
        let claims = Object::from([
            ("sub".into(), Value::String(subject.into())),
            ("email".into(), Value::String(email.into())),
            ("type".into(), Value::String("access".into())),
            ("iss".into(), Value::String(ISSUER.into())),
            ("aud".into(), Value::String(AUDIENCE.into())),
            ("iat".into(), Value::from(now)),
            ("exp".into(), Value::from(expires)),
        ]);
        let input = format!(
            "{HEADER}.{}",
            encode(json::encode(&Value::Object(claims)).as_bytes())
        );
        Ok((
            format!("{input}.{}", encode(&hmac(&self.secret, input.as_bytes()))),
            expires,
        ))
    }
    pub fn verify(&self, token: &str, now: u64) -> Result<Claims, Error> {
        if token.len() > 8192 {
            return Err(Error::Invalid);
        }
        let parts: Vec<_> = token.split('.').collect();
        if parts.len() != 3 || parts[0] != HEADER {
            return Err(Error::Invalid);
        }
        let signature = super::jwt::decode(parts[2], 32).map_err(|_| Error::Invalid)?;
        let expected = hmac(
            &self.secret,
            &token.as_bytes()[..parts[0].len() + 1 + parts[1].len()],
        );
        if signature.len() != 32
            || signature
                .iter()
                .zip(expected)
                .fold(0u8, |a, (b, c)| a | (b ^ c))
                != 0
        {
            return Err(Error::Invalid);
        }
        let bytes = super::jwt::decode(parts[1], 6144).map_err(|_| Error::Invalid)?;
        let Value::Object(claims) =
            json::parse(std::str::from_utf8(&bytes).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        for (k, v) in [("iss", ISSUER), ("aud", AUDIENCE), ("type", "access")] {
            if claims.get(k) != Some(&Value::String(v.into())) {
                return Err(Error::Invalid);
            }
        }
        let issued = number(&claims, "iat")?;
        let expires = number(&claims, "exp")?;
        if issued > now || expires <= now || expires <= issued || expires - issued > self.lifetime {
            return Err(Error::Invalid);
        }
        let Some(Value::String(subject)) = claims.get("sub") else {
            return Err(Error::Invalid);
        };
        if subject.is_empty() || subject.len() > 512 || subject.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        Ok(Claims {
            subject: subject.clone(),
            expires,
        })
    }
}
pub fn recognizes(token: &str) -> bool {
    token.split('.').next() == Some(HEADER)
}
pub fn now() -> Result<u64, Error> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Error::Invalid)
}
fn number(o: &Object, k: &str) -> Result<u64, Error> {
    match o.get(k) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
fn encode(bytes: &[u8]) -> String {
    crate::base64::encode(bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_tokens_bind_signature_type_issuer_and_time() {
        let tokens = Tokens::new(&[42; 32], 1).unwrap();
        assert_eq!(
            tokens
                .verify(
                    include_str!("../../tests/fixtures/local-access.jwt").trim(),
                    100
                )
                .unwrap()
                .subject,
            "fixture-user"
        );
        let (token, expiry) = tokens.issue("owner", "a@example.test", 100).unwrap();
        assert_eq!(expiry, 3700);
        assert_eq!(tokens.verify(&token, 100).unwrap().subject, "owner");
        assert!(tokens.verify(&token, 3700).is_err());
        assert!(tokens.verify(&token, 99).is_err());
        assert!(
            Tokens::new(&[43; 32], 1)
                .unwrap()
                .verify(&token, 100)
                .is_err()
        );
        let changed = token.replacen(HEADER, "eyJhbGciOiJub25lIn0", 1);
        assert!(tokens.verify(&changed, 100).is_err());
        assert!(tokens.verify(&(token.clone() + "="), 100).is_err());
        assert!(tokens.verify(&(token + ".extra"), 100).is_err());
        assert!(Tokens::new(b"short", 1).is_err());
    }
}
