//! Ed25519 JWK representation, RFC 7638 thumbprints, and SPIFFE trust bundles.

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Error;

/// Public Ed25519 JSON Web Key (`kty = "OKP"`, `crv = "Ed25519"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ed25519Jwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    #[serde(rename = "use", skip_serializing_if = "Option::is_none")]
    pub key_use: Option<String>,
}

impl Ed25519Jwk {
    /// Build a public JWK from an Ed25519 verifying key.
    pub fn from_verifying_key(key: &VerifyingKey, kid: Option<String>) -> Self {
        Self {
            kty: "OKP".to_string(),
            crv: "Ed25519".to_string(),
            x: URL_SAFE_NO_PAD.encode(key.to_bytes()),
            kid,
            alg: Some("EdDSA".to_string()),
            key_use: Some("sig".to_string()),
        }
    }

    /// Decode and validate the Ed25519 verifying key.
    pub fn to_verifying_key(&self) -> Result<VerifyingKey, Error> {
        if self.kty != "OKP" || self.crv != "Ed25519" {
            return Err(Error::InvalidJwk(format!(
                "expected OKP/Ed25519, got {}/{}",
                self.kty, self.crv
            )));
        }
        let raw = URL_SAFE_NO_PAD
            .decode(&self.x)
            .map_err(|_| Error::InvalidJwk("invalid base64url x coordinate".into()))?;
        let bytes: [u8; 32] = raw
            .try_into()
            .map_err(|_| Error::InvalidJwk("Ed25519 public key must be 32 bytes".into()))?;
        VerifyingKey::from_bytes(&bytes)
            .map_err(|e| Error::InvalidJwk(format!("invalid Ed25519 key: {e}")))
    }

    /// Compute the canonical RFC 7638 SHA-256 JWK thumbprint (`jkt`).
    ///
    /// For OKP keys, the canonical JSON members are lexicographically ordered:
    /// `{"crv":"Ed25519","kty":"OKP","x":"..."}`.
    pub fn thumbprint_sha256(&self) -> Result<String, Error> {
        let _ = self.to_verifying_key()?;
        let canonical = format!(
            r#"{{"crv":"{}","kty":"{}","x":"{}"}}"#,
            self.crv, self.kty, self.x
        );
        let digest = Sha256::digest(canonical.as_bytes());
        Ok(URL_SAFE_NO_PAD.encode(digest))
    }
}

/// A SPIFFE trust bundle mapping `kid` → Ed25519 verifying key for a trust domain.
#[derive(Clone, Debug)]
pub struct TrustBundle {
    trust_domain: String,
    keys: BTreeMap<String, VerifyingKey>,
}

#[derive(Deserialize)]
struct JwkSetWire {
    keys: Vec<Ed25519Jwk>,
}

impl TrustBundle {
    /// Create an empty trust bundle for `trust_domain`.
    pub fn new(trust_domain: impl Into<String>) -> Self {
        Self {
            trust_domain: trust_domain.into(),
            keys: BTreeMap::new(),
        }
    }

    /// Insert a trusted verifying key under `kid`.
    pub fn insert(&mut self, kid: impl Into<String>, key: VerifyingKey) {
        self.keys.insert(kid.into(), key);
    }

    /// Parse a JWKS JSON document (`{"keys":[...]}`) into a trust bundle.
    pub fn from_jwks_json(trust_domain: impl Into<String>, jwks_json: &str) -> Result<Self, Error> {
        let wire: JwkSetWire = serde_json::from_str(jwks_json)
            .map_err(|e| Error::InvalidBundle(format!("malformed JWKS JSON: {e}")))?;
        let mut bundle = Self::new(trust_domain);
        for jwk in wire.keys {
            if jwk.kty == "OKP" && jwk.crv == "Ed25519" {
                let Some(kid) = jwk.kid.clone().filter(|k| !k.trim().is_empty()) else {
                    continue;
                };
                let vk = jwk.to_verifying_key()?;
                bundle.insert(kid, vk);
            }
        }
        if bundle.keys.is_empty() {
            return Err(Error::InvalidBundle(
                "JWKS contained no usable Ed25519 keys with kid".into(),
            ));
        }
        Ok(bundle)
    }

    /// Trust domain associated with this bundle.
    pub fn trust_domain(&self) -> &str {
        &self.trust_domain
    }

    /// Look up a verifying key by `kid`.
    pub fn get(&self, kid: &str) -> Option<&VerifyingKey> {
        self.keys.get(kid)
    }
}
