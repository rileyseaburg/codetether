//! RFC 9449 DPoP (Demonstrating Proof-of-Possession) proof signing and verification.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tether_id_spiffe::Ed25519Jwk;

use crate::{Error, ReplayGuard};

/// Required `typ` header for RFC 9449 DPoP proofs.
pub const DPOP_TYP: &str = "dpop+jwt";

/// Default maximum proof age (`iat` window) in seconds.
pub const DEFAULT_DPOP_MAX_AGE_SECS: i64 = 120;

/// Default allowed clock skew for DPoP proofs in seconds.
pub const DEFAULT_DPOP_CLOCK_SKEW_SECS: i64 = 30;

#[derive(Debug, Serialize, Deserialize)]
struct DpopHeader {
    typ: String,
    alg: String,
    jwk: Ed25519Jwk,
}

#[derive(Debug, Serialize, Deserialize)]
struct DpopClaims {
    jti: String,
    htm: String,
    htu: String,
    iat: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ath: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nonce: Option<String>,
}

/// Verified DPoP proof metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedDpop {
    /// RFC 7638 SHA-256 JWK thumbprint (`cnf.jkt`).
    pub jkt: String,
    pub jti: String,
    pub htm: String,
    pub htu: String,
    pub iat: i64,
}

/// Ed25519 key pair used by an agent/worker to sign RFC 9449 DPoP proofs.
pub struct DpopSigner {
    signing_key: SigningKey,
    public_jwk: Ed25519Jwk,
    jkt: String,
}

impl DpopSigner {
    /// Create a signer from an Ed25519 signing key.
    pub fn from_signing_key(signing_key: SigningKey) -> Result<Self, Error> {
        let public_jwk = Ed25519Jwk::from_verifying_key(&signing_key.verifying_key(), None);
        let jkt = public_jwk.thumbprint_sha256()?;
        Ok(Self {
            signing_key,
            public_jwk,
            jkt,
        })
    }

    /// RFC 7638 SHA-256 JWK thumbprint (`jkt`) of this signer's public key.
    pub fn jkt(&self) -> &str {
        &self.jkt
    }

    /// Public JWK embedded in DPoP proofs.
    pub fn public_jwk(&self) -> &Ed25519Jwk {
        &self.public_jwk
    }

    /// Mint a signed DPoP proof JWT for an HTTP request.
    ///
    /// Pass `access_token` when calling a resource server (sets `ath`); omit it
    /// when calling the authorization server's token endpoint.
    pub fn create_proof(
        &self,
        htm: &str,
        htu: &str,
        now_secs: i64,
        jti: &str,
        access_token: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<String, Error> {
        let header = DpopHeader {
            typ: DPOP_TYP.to_string(),
            alg: "EdDSA".to_string(),
            jwk: self.public_jwk.clone(),
        };
        let claims = DpopClaims {
            jti: jti.to_string(),
            htm: htm.to_ascii_uppercase(),
            htu: strip_query_and_fragment(htu).to_string(),
            iat: now_secs,
            ath: access_token.map(access_token_hash),
            nonce: nonce.map(str::to_string),
        };
        let h_b64 = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&header).map_err(|e| Error::InvalidDpop(e.to_string()))?,
        );
        let p_b64 = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&claims).map_err(|e| Error::InvalidDpop(e.to_string()))?,
        );
        let signing_input = format!("{h_b64}.{p_b64}");
        let sig = self.signing_key.sign(signing_input.as_bytes());
        let s_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        Ok(format!("{signing_input}.{s_b64}"))
    }
}

/// Verifier for incoming RFC 9449 DPoP proofs.
pub struct DpopVerifier {
    max_age_secs: i64,
    clock_skew_secs: i64,
}

impl Default for DpopVerifier {
    fn default() -> Self {
        Self {
            max_age_secs: DEFAULT_DPOP_MAX_AGE_SECS,
            clock_skew_secs: DEFAULT_DPOP_CLOCK_SKEW_SECS,
        }
    }
}

impl DpopVerifier {
    pub fn new(max_age_secs: i64, clock_skew_secs: i64) -> Self {
        Self {
            max_age_secs,
            clock_skew_secs,
        }
    }

    /// Verify a DPoP proof against expected HTTP method, canonical URL, optional
    /// access token (`ath`), optional expected key thumbprint (`cnf.jkt`), and replay guard.
    #[allow(clippy::too_many_arguments)]
    pub fn verify(
        &self,
        proof: &str,
        expected_htm: &str,
        expected_htu: &str,
        now_secs: i64,
        access_token: Option<&str>,
        expected_jkt: Option<&str>,
        replay_guard: Option<&dyn ReplayGuard>,
    ) -> Result<VerifiedDpop, Error> {
        let mut parts = proof.split('.');
        let (Some(h_b64), Some(p_b64), Some(s_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(Error::InvalidDpop("DPoP proof must have 3 dot-separated parts".into()));
        };

        let header_bytes = URL_SAFE_NO_PAD
            .decode(h_b64)
            .map_err(|_| Error::InvalidDpop("invalid header base64url".into()))?;
        let header: DpopHeader = serde_json::from_slice(&header_bytes)
            .map_err(|e| Error::InvalidDpop(format!("invalid header JSON: {e}")))?;

        if !header.typ.eq_ignore_ascii_case(DPOP_TYP) {
            return Err(Error::InvalidDpop(format!("expected typ={DPOP_TYP}, got {}", header.typ)));
        }
        if header.alg != "EdDSA" {
            return Err(Error::InvalidDpop(format!("unsupported DPoP alg {}", header.alg)));
        }

        let verifying_key = header.jwk.to_verifying_key()?;
        let jkt = header.jwk.thumbprint_sha256()?;
        if let Some(expected) = expected_jkt {
            if jkt != expected {
                return Err(Error::DpopBindingMismatch);
            }
        }

        let sig_bytes = URL_SAFE_NO_PAD
            .decode(s_b64)
            .map_err(|_| Error::InvalidDpop("invalid signature base64url".into()))?;
        let signature = Signature::from_slice(&sig_bytes).map_err(|_| Error::DpopSignatureInvalid)?;
        let signing_input = format!("{h_b64}.{p_b64}");
        verifying_key
            .verify(signing_input.as_bytes(), &signature)
            .map_err(|_| Error::DpopSignatureInvalid)?;

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(p_b64)
            .map_err(|_| Error::InvalidDpop("invalid payload base64url".into()))?;
        let claims: DpopClaims = serde_json::from_slice(&payload_bytes)
            .map_err(|e| Error::InvalidDpop(format!("invalid payload JSON: {e}")))?;

        if claims.jti.trim().is_empty() {
            return Err(Error::InvalidDpop("missing jti".into()));
        }
        if !claims.htm.eq_ignore_ascii_case(expected_htm) {
            return Err(Error::DpopRequestMismatch(format!(
                "htm mismatch: expected {expected_htm}, got {}",
                claims.htm
            )));
        }
        let canonical_expected = strip_query_and_fragment(expected_htu);
        let canonical_actual = strip_query_and_fragment(&claims.htu);
        if canonical_actual != canonical_expected {
            return Err(Error::DpopRequestMismatch(format!(
                "htu mismatch: expected {canonical_expected}, got {canonical_actual}"
            )));
        }
        if claims.iat > now_secs + self.clock_skew_secs {
            return Err(Error::DpopExpiredOrFuture);
        }
        if now_secs - claims.iat > self.max_age_secs + self.clock_skew_secs {
            return Err(Error::DpopExpiredOrFuture);
        }

        if let Some(token) = access_token {
            let expected_ath = access_token_hash(token);
            if claims.ath.as_deref() != Some(expected_ath.as_str()) {
                return Err(Error::DpopAthMismatch);
            }
        }

        if let Some(guard) = replay_guard {
            guard.check_and_record(&jkt, &claims.jti, now_secs, self.max_age_secs + self.clock_skew_secs)?;
        }

        Ok(VerifiedDpop {
            jkt,
            jti: claims.jti,
            htm: claims.htm,
            htu: claims.htu,
            iat: claims.iat,
        })
    }
}

/// Compute the RFC 9449 `ath` claim: base64url(SHA-256(ASCII(access_token))).
pub fn access_token_hash(access_token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(access_token.as_bytes()))
}

/// Strip query string and fragment from a URL per RFC 9449 Section 4.2.
pub fn strip_query_and_fragment(url: &str) -> &str {
    let without_frag = url.split('#').next().unwrap_or(url);
    without_frag.split('?').next().unwrap_or(without_frag)
}
