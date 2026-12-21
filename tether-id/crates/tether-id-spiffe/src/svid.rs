//! SPIFFE JWT-SVID signing (for tests/issuers) and strict verification.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};
use serde::{Deserialize, Serialize};

use crate::{Error, SpiffeId, TrustBundle};

/// Default maximum JWT-SVID lifetime (10 minutes, matching Keycloak SPIFFE guidance).
pub const DEFAULT_MAX_SVID_LIFETIME_SECS: i64 = 600;

/// Default allowed clock skew in seconds.
pub const DEFAULT_CLOCK_SKEW_SECS: i64 = 30;

#[derive(Debug, Serialize, Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    typ: Option<String>,
    #[serde(default)]
    kid: Option<String>,
}

/// Audience claim supporting either a single string or an array of strings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Audience {
    Single(String),
    Multiple(Vec<String>),
}

impl Audience {
    pub fn contains(&self, expected: &str) -> bool {
        match self {
            Self::Single(a) => a == expected,
            Self::Multiple(list) => list.iter().any(|a| a == expected),
        }
    }
}

/// SPIFFE JWT-SVID payload claims.
///
/// Note: per the SPIFFE JWT-SVID spec (and Keycloak SPIFFE federation),
/// `iss` is optional and intentionally NOT required.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwtSvidClaims {
    pub sub: String,
    pub aud: Audience,
    pub exp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
}

/// Verified SPIFFE JWT-SVID identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedSvid {
    pub spiffe_id: SpiffeId,
    pub exp: i64,
    pub iat: Option<i64>,
    pub jti: Option<String>,
}

/// Strict verifier for SPIFFE JWT-SVIDs against a [`TrustBundle`].
#[derive(Clone, Debug)]
pub struct SvidVerifier {
    bundle: TrustBundle,
    expected_audience: String,
    max_lifetime_secs: i64,
    clock_skew_secs: i64,
}

impl SvidVerifier {
    /// Create a verifier with the default 600s max lifetime and 30s clock skew.
    pub fn new(bundle: TrustBundle, expected_audience: impl Into<String>) -> Self {
        Self {
            bundle,
            expected_audience: expected_audience.into(),
            max_lifetime_secs: DEFAULT_MAX_SVID_LIFETIME_SECS,
            clock_skew_secs: DEFAULT_CLOCK_SKEW_SECS,
        }
    }

    /// Override the maximum accepted token lifetime in seconds.
    pub fn with_max_lifetime_secs(mut self, secs: i64) -> Self {
        self.max_lifetime_secs = secs;
        self
    }

    /// Override clock skew tolerance in seconds.
    pub fn with_clock_skew_secs(mut self, secs: i64) -> Self {
        self.clock_skew_secs = secs;
        self
    }

    /// Verify `token` at UTC epoch timestamp `now_secs`.
    pub fn verify(&self, token: &str, now_secs: i64) -> Result<VerifiedSvid, Error> {
        let mut parts = token.split('.');
        let (Some(h_b64), Some(p_b64), Some(s_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(Error::InvalidJwt("token must have 3 dot-separated parts".into()));
        };

        let header_bytes = URL_SAFE_NO_PAD
            .decode(h_b64)
            .map_err(|_| Error::InvalidJwt("invalid header base64url".into()))?;
        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|e| Error::InvalidJwt(format!("invalid header JSON: {e}")))?;

        if header.alg != "EdDSA" {
            return Err(Error::UnsupportedAlgorithm(header.alg));
        }
        let kid = header
            .kid
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| Error::InvalidJwt("missing kid header".into()))?;
        let verifying_key = self
            .bundle
            .get(&kid)
            .ok_or_else(|| Error::UnknownKeyId(kid))?;

        let sig_bytes = URL_SAFE_NO_PAD
            .decode(s_b64)
            .map_err(|_| Error::InvalidJwt("invalid signature base64url".into()))?;
        let signature = Signature::from_slice(&sig_bytes)
            .map_err(|_| Error::SignatureInvalid)?;
        let signing_input = format!("{h_b64}.{p_b64}");
        verifying_key
            .verify(signing_input.as_bytes(), &signature)
            .map_err(|_| Error::SignatureInvalid)?;

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(p_b64)
            .map_err(|_| Error::InvalidJwt("invalid payload base64url".into()))?;
        let claims: JwtSvidClaims = serde_json::from_slice(&payload_bytes)
            .map_err(|e| Error::InvalidJwt(format!("invalid claims JSON: {e}")))?;

        let spiffe_id = SpiffeId::parse(&claims.sub)?;
        if spiffe_id.trust_domain() != self.bundle.trust_domain() {
            return Err(Error::TrustDomainMismatch {
                expected: self.bundle.trust_domain().to_string(),
                actual: spiffe_id.trust_domain().to_string(),
            });
        }
        if !claims.aud.contains(&self.expected_audience) {
            return Err(Error::AudienceMismatch {
                expected: self.expected_audience.clone(),
            });
        }
        if claims.exp <= now_secs - self.clock_skew_secs {
            return Err(Error::Expired);
        }
        if let Some(nbf) = claims.nbf {
            if nbf > now_secs + self.clock_skew_secs {
                return Err(Error::NotYetValid);
            }
        }
        if let Some(iat) = claims.iat {
            if iat > now_secs + self.clock_skew_secs {
                return Err(Error::NotYetValid);
            }
            if claims.exp - iat > self.max_lifetime_secs {
                return Err(Error::LifetimeExceeded {
                    max_secs: self.max_lifetime_secs,
                    actual_secs: claims.exp - iat,
                });
            }
        } else if claims.exp - now_secs > self.max_lifetime_secs + self.clock_skew_secs {
            return Err(Error::LifetimeExceeded {
                max_secs: self.max_lifetime_secs,
                actual_secs: claims.exp - now_secs,
            });
        }

        Ok(VerifiedSvid {
            spiffe_id,
            exp: claims.exp,
            iat: claims.iat,
            jti: claims.jti,
        })
    }
}

/// Mint an EdDSA-signed SPIFFE JWT-SVID (useful for local issuers and tests).
pub fn sign_jwt_svid(
    signing_key: &SigningKey,
    kid: &str,
    claims: &JwtSvidClaims,
) -> Result<String, Error> {
    let header = JwtHeader {
        alg: "EdDSA".to_string(),
        typ: Some("JWT".to_string()),
        kid: Some(kid.to_string()),
    };
    let h_b64 = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&header).map_err(|e| Error::InvalidJwt(e.to_string()))?,
    );
    let p_b64 = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(claims).map_err(|e| Error::InvalidJwt(e.to_string()))?,
    );
    let signing_input = format!("{h_b64}.{p_b64}");
    let sig = signing_key.sign(signing_input.as_bytes());
    let s_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    Ok(format!("{signing_input}.{s_b64}"))
}
