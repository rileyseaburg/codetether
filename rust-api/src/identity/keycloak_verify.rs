//! Issuer-bound verification of Keycloak bearer access tokens. Key material is
//! supplied by trusted application configuration, never by the incoming token.
#[path = "keycloak_id.rs"]
mod id;
pub use id::{IdTokenError,VerifiedIdToken};
use super::{jwt, keycloak};
use crate::json::{self, Object, Value};
use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    KeysUnavailable,
    KeysExpired,
    Token(jwt::Error),
    Claims(keycloak::Error),
    Purpose,
    Subject,
}

/// No public constructor: issuer, signature, audience, time, purpose and subject
/// checks must succeed before this value can be produced.
/// No Debug/Display implementation: claims may contain personal information.
pub struct VerifiedAccessToken {
    claims: Object,
    subject: String,
    realm: String,
}
impl VerifiedAccessToken {
    /// Authenticated claims; application-specific fields still require schema
    /// validation and must not replace database-backed tenant authorization.
    pub fn claims(&self) -> &Object {
        &self.claims
    }
    pub fn subject(&self) -> &str {
        &self.subject
    }
    pub fn realm(&self) -> &str {
        &self.realm
    }
}

pub struct TrustedIssuer {
    issuer: String,
    policy: keycloak::ClaimsPolicy,
    jwks: String,
    keys_valid_until: i64,
    source: Option<PathBuf>,
}

/// Extract a verified access-token subject, deriving one only when `sub` is absent.
///
/// ```ignore
/// let subject = extract_subject(claims)?;
/// ```
fn extract_subject(claims: &Object) -> Result<String, Error> {
    match claims.get("sub") {
        Some(Value::String(subject)) => {
            if subject.is_empty() || subject.len() > 1024 || subject.chars().any(char::is_control) {
                return Err(Error::Subject);
            }
            Ok(subject.clone())
        }
        Some(_) => Err(Error::Subject),
        None => {
            let identity = ["email", "preferred_username"]
                .iter()
                .filter_map(|key| claims.get(*key))
                .find_map(|value| match value {
                    Value::String(value)
                        if !value.trim().is_empty()
                            && value.len() <= 1024
                            && !value.chars().any(char::is_control) => Some(value.as_str()),
                    _ => None,
                })
                .ok_or(Error::Subject)?;
            let digest = crate::hash::sha256(identity.trim().to_ascii_lowercase().as_bytes());
            let hex: String = digest[..12].iter().map(|byte| format!("{byte:02x}")).collect();
            Ok(format!("keycloak:{hex}"))
        }
    }
}

impl TrustedIssuer {
    pub(crate) fn configuration(&self) -> (&str, &str) {
        (&self.issuer, &self.policy.default_realm)
    }

    /// The caller vouches for the provenance of this JWKS and its binding to
    /// this exact issuer. Expiry bounds how long this key snapshot can be used.
    pub fn new(
        issuer: String,
        realm: String,
        audiences: BTreeSet<String>,
        jwks: String,
        keys_valid_until: i64,
    ) -> Result<Self, Error> {
        if !(issuer.starts_with("https://") || issuer.starts_with("http://"))
            || issuer.len() > 2048
            || issuer.ends_with('/')
            || issuer
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#'))
            || audiences.is_empty()
            || audiences.len() > 64
            || audiences
                .iter()
                .any(|a| a.is_empty() || a.len() > 1024 || a.chars().any(char::is_control))
            || jwks.len() > 262144
            || keys_valid_until <= 0
        {
            return Err(Error::Configuration);
        }
        let authority = issuer
            .split_once("://")
            .unwrap()
            .1
            .split('/')
            .next()
            .unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err(Error::Configuration);
        }
        if keycloak::issuer_for_realm(&issuer, &issuer, &realm).map_err(|_| Error::Configuration)?
            != issuer
        {
            return Err(Error::Configuration);
        }
        let Value::Object(document) = json::parse(&jwks).map_err(|_| Error::Configuration)? else {
            return Err(Error::Configuration);
        };
        let Some(Value::Array(keys)) = document.get("keys") else {
            return Err(Error::Configuration);
        };
        if keys.is_empty() || keys.len() > 64 {
            return Err(Error::Configuration);
        }
        let mut seen = BTreeSet::new();
        for key in keys {
            let Value::Object(key) = key else {
                return Err(Error::Configuration);
            };
            let Some(Value::String(kid)) = key.get("kid") else {
                return Err(Error::Configuration);
            };
            if kid.is_empty()
                || kid.len() > 256
                || kid.chars().any(char::is_control)
                || !seen.insert(kid)
            {
                return Err(Error::Configuration);
            }
        }
        Ok(Self {
            policy: keycloak::ClaimsPolicy {
                configured_issuer: issuer.clone(),
                transport_url: issuer.clone(),
                default_realm: realm,
                audiences,
            },
            issuer,
            jwks,
            keys_valid_until,
            source: None,
        })
    }

    /// Validate a trusted mount and reload it on each verification.
    /// No URL is read from a token, and reload does not extend its deadline.
    /// Symlinks are allowed for managed configuration mounts. The caller must
    /// control the file and its directory. No stale snapshot fallback occurs.
    pub fn from_file(
        issuer: String,
        realm: String,
        audiences: BTreeSet<String>,
        path: &Path,
        keys_valid_until: i64,
    ) -> Result<Self, Error> {
        if !path.is_absolute() {
            return Err(Error::Configuration);
        }
        let mut snapshot = Self::load_file(issuer, realm, audiences, path, keys_valid_until)?;
        snapshot.source = Some(path.to_owned());
        Ok(snapshot)
    }

    fn load_file(
        issuer: String,
        realm: String,
        audiences: BTreeSet<String>,
        path: &Path,
        keys_valid_until: i64,
    ) -> Result<Self, Error> {
        if !std::fs::metadata(path)
            .map_err(|_| Error::KeysUnavailable)?
            .is_file()
        {
            return Err(Error::KeysUnavailable);
        }
        let file = std::fs::File::open(path).map_err(|_| Error::KeysUnavailable)?;
        if !file
            .metadata()
            .map_err(|_| Error::KeysUnavailable)?
            .is_file()
        {
            return Err(Error::KeysUnavailable);
        }
        let mut bytes = Vec::new();
        file.take(262145)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::KeysUnavailable)?;
        let jwks = String::from_utf8(bytes).map_err(|_| Error::Configuration)?;
        Self::new(issuer, realm, audiences, jwks, keys_valid_until)
    }

    /// `now` is trusted server UTC seconds, never a request-supplied timestamp.
    /// A success still requires tenant resolution and authorization before use.
    pub fn verify(&self, compact: &str, now: i64) -> Result<VerifiedAccessToken, Error> {
        if now >= self.keys_valid_until {
            return Err(Error::KeysExpired);
        }
        if let Some(path) = &self.source {
            return Self::load_file(
                self.issuer.clone(),
                self.policy.default_realm.clone(),
                self.policy.audiences.clone(),
                path,
                self.keys_valid_until,
            )?
            .verify(compact, now);
        }
        let token = jwt::UnverifiedToken::parse(compact).map_err(Error::Token)?;
        let claims = token.unverified_claims();
        // Check exact issuer independently of realm selection: even issuers
        // sharing a signing key must not share this trust configuration.
        if claims.get("iss") != Some(&Value::String(self.issuer.clone())) {
            return Err(Error::Claims(keycloak::Error::Issuer));
        }
        let key = token.select_key(&self.jwks).map_err(Error::Token)?;
        token.verify_signature(&key).map_err(Error::Token)?;
        let realm = self
            .policy
            .check_claims(claims, now)
            .map_err(Error::Claims)?;
        // Reject refresh, ID, logout and proof-of-possession tokens on this
        // bearer-only path, even when their signatures and audiences are valid.
        if claims.get("typ") != Some(&Value::String("Bearer".into())) || claims.contains_key("cnf")
        {
            return Err(Error::Purpose);
        }
        let subject = extract_subject(claims)?;
        Ok(VerifiedAccessToken {
            claims: claims.clone(),
            subject,
            realm,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(input: &str) -> Object {
        let Value::Object(claims) = json::parse(input).unwrap() else {
            panic!("test claims must be an object");
        };
        claims
    }

    #[test]
    fn explicit_sub_is_returned_verbatim() {
        assert_eq!(extract_subject(&claims(r#"{"sub":"user-123"}"#)), Ok("user-123".into()));
    }

    #[test]
    fn empty_sub_fails_even_with_email() {
        assert_eq!(extract_subject(&claims(r#"{"sub":"","email":"alice@example.com"}"#)), Err(Error::Subject));
    }

    #[test]
    fn missing_sub_derives_subject_from_email() {
        assert_eq!(extract_subject(&claims(r#"{"email":"Alice@example.com"}"#)), Ok("keycloak:ff8d9819fc0e12bf0d24892e".into()));
    }

    #[test]
    fn missing_sub_derives_subject_from_preferred_username() {
        assert_eq!(extract_subject(&claims(r#"{"preferred_username":"Alice"}"#)), Ok("keycloak:2bd806c97f0e00af1a1fc332".into()));
    }

    #[test]
    fn missing_subject_and_identity_fails() {
        assert_eq!(extract_subject(&claims(r#"{}"#)), Err(Error::Subject));
    }
}