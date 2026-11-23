//! SPIFFE IDs and trust-domain-bound RS256 JWT-SVID verification.
//! No ambient key lookup, URI fetching, tenant inference or role grants.
use super::jwt::{self, RsaPublicKey, UnverifiedToken};
use crate::json::{self, Object, Value};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Identity,
    ExpiredBundle,
    BundleUnavailable,
    Token(jwt::Error),
    Claims,
    Signature,
}

/// Parsed URI only; this type does not establish an authenticated identity.
#[derive(Clone, PartialEq, Eq)]
pub struct SpiffeId {
    domain: String,
    path: String,
}
impl SpiffeId {
    pub fn parse(uri: &str) -> Result<Self, Error> {
        if uri.len() > 2048 || !uri.is_ascii() {
            return Err(Error::Identity);
        }
        let (scheme, rest) = uri.split_once("://").ok_or(Error::Identity)?;
        if !scheme.eq_ignore_ascii_case("spiffe") {
            return Err(Error::Identity);
        }
        let (domain, path) = rest
            .split_once('/')
            .map_or((rest, ""), |(d, _)| (d, &rest[d.len()..]));
        if domain.is_empty()
            || domain.len() > 255
            || !domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        {
            return Err(Error::Identity);
        }
        if !path.is_empty()
            && path[1..].split('/').any(|part| {
                part.is_empty()
                    || part == "."
                    || part == ".."
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
            })
        {
            return Err(Error::Identity);
        }
        Ok(Self {
            domain: domain.to_ascii_lowercase(),
            path: path.into(),
        })
    }
    pub fn trust_domain(&self) -> &str {
        &self.domain
    }
    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn uri(&self) -> String {
        format!("spiffe://{}{}", self.domain, self.path)
    }
}

/// Produced only after signature, trust domain, audience and time validation.
/// Application authorization must still resolve this identity to its bindings.
pub struct VerifiedSvid {
    id: SpiffeId,
    claims: Object,
    valid_until: i64,
}
impl VerifiedSvid {
    pub fn id(&self) -> &SpiffeId {
        &self.id
    }
    pub fn claims(&self) -> &Object {
        &self.claims
    }
    /// The earlier of token expiry and the trusted bundle snapshot deadline.
    pub fn valid_until(&self) -> i64 {
        self.valid_until
    }
}

/// Trusted SPIFFE bundle snapshot, explicitly bound to one trust domain.
/// Only RS256 JWT-SVID keys are currently supported. Other algorithms are not
/// treated as equivalent, and ordinary OIDC `use=sig` keys are never consumed.
pub struct TrustedBundle {
    domain: String,
    audience: String,
    issuer: Option<String>,
    valid_until: i64,
    keys: Vec<(String, RsaPublicKey)>,
}
impl TrustedBundle {
    pub fn new(
        domain: &str,
        audience: &str,
        issuer: Option<String>,
        bundle: &str,
        valid_until: i64,
    ) -> Result<Self, Error> {
        let id =
            SpiffeId::parse(&format!("spiffe://{domain}")).map_err(|_| Error::Configuration)?;
        if !id.path.is_empty()
            || !text(audience, 1024)
            || valid_until <= 0
            || bundle.len() > 262144
            || issuer.as_ref().is_some_and(|v| !text(v, 2048))
        {
            return Err(Error::Configuration);
        }
        let Value::Object(bundle) = json::parse(bundle).map_err(|_| Error::Configuration)? else {
            return Err(Error::Configuration);
        };
        let Some(Value::Array(entries)) = bundle.get("keys") else {
            return Err(Error::Configuration);
        };
        if entries.len() > 64 {
            return Err(Error::Configuration);
        }
        let mut keys = Vec::new();
        let mut seen = BTreeSet::new();
        for entry in entries {
            let Value::Object(key) = entry else {
                return Err(Error::Configuration);
            };
            if key.get("use") != Some(&Value::String("jwt-svid".into())) {
                continue;
            }
            let Some(Value::String(kid)) = key.get("kid") else {
                return Err(Error::Configuration);
            };
            if !text(kid, 256) || !seen.insert(kid.clone()) {
                return Err(Error::Configuration);
            }
            if key.get("kty") != Some(&Value::String("RSA".into()))
                || key
                    .get("alg")
                    .is_some_and(|v| v != &Value::String("RS256".into()))
            {
                continue;
            }
            keys.push((
                kid.clone(),
                RsaPublicKey::parse_svid(key).map_err(|_| Error::Configuration)?,
            ));
        }
        if keys.is_empty() {
            return Err(Error::Configuration);
        }
        Ok(Self {
            domain: id.domain,
            audience: audience.into(),
            issuer,
            valid_until,
            keys,
        })
    }
    pub fn verify(&self, compact: &str, now: i64) -> Result<VerifiedSvid, Error> {
        if now >= self.valid_until {
            return Err(Error::ExpiredBundle);
        }
        let token = UnverifiedToken::parse_svid(compact).map_err(Error::Token)?;
        let claims = token.unverified_claims();
        let Some(Value::String(subject)) = claims.get("sub") else {
            return Err(Error::Claims);
        };
        let id = SpiffeId::parse(subject)?;
        if id.domain != self.domain {
            return Err(Error::Identity);
        }
        let candidates = self
            .keys
            .iter()
            .filter(|(kid, _)| token.key_id().is_empty() || token.key_id() == kid);
        if !candidates
            .into_iter()
            .any(|(_, key)| token.verify_signature(key).is_ok())
        {
            return Err(Error::Signature);
        }
        let audience = match claims.get("aud") {
            Some(Value::String(value)) if text(value, 1024) => value == &self.audience,
            Some(Value::Array(values))
                if !values.is_empty()
                    && values.len() <= 64
                    && values
                        .iter()
                        .all(|v| matches!(v,Value::String(s) if text(s,1024))) =>
            {
                values
                    .iter()
                    .any(|v| v == &Value::String(self.audience.clone()))
            }
            _ => false,
        };
        let expires = integer(claims, "exp")?;
        if !audience || expires <= now {
            return Err(Error::Claims);
        }
        for field in ["nbf", "iat"] {
            if claims.contains_key(field) && integer(claims, field)? > now {
                return Err(Error::Claims);
            }
        }
        if self
            .issuer
            .as_ref()
            .is_some_and(|expected| claims.get("iss") != Some(&Value::String(expected.clone())))
        {
            return Err(Error::Claims);
        }
        Ok(VerifiedSvid {
            id,
            claims: claims.clone(),
            valid_until: expires.min(self.valid_until),
        })
    }
}
fn text(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}
fn integer(claims: &Object, field: &str) -> Result<i64, Error> {
    match claims.get(field) {
        Some(Value::Number(number)) => number.as_str().parse().map_err(|_| Error::Claims),
        _ => Err(Error::Claims),
    }
}
