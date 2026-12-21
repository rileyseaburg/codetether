//! SPIFFE ID parsing, Ed25519 trust bundles, rotating SVID sources, and JWT-SVID verification.

pub mod id;
pub mod jwk;
pub mod source;
pub mod svid;

pub use id::SpiffeId;
pub use jwk::{Ed25519Jwk, TrustBundle};
pub use source::{RotatingFileSvidSource, SvidSource, WorkloadSocketPath};
pub use svid::{
    Audience, DEFAULT_CLOCK_SKEW_SECS, DEFAULT_MAX_SVID_LIFETIME_SECS, JwtSvidClaims,
    SvidVerifier, VerifiedSvid, sign_jwt_svid,
};

use thiserror::Error;

/// Errors produced by `tether-id-spiffe`.
#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid SPIFFE ID: {0}")]
    InvalidSpiffeId(String),
    #[error("invalid JWK: {0}")]
    InvalidJwk(String),
    #[error("invalid trust bundle: {0}")]
    InvalidBundle(String),
    #[error("invalid JWT: {0}")]
    InvalidJwt(String),
    #[error("unsupported JWT algorithm: {0}")]
    UnsupportedAlgorithm(String),
    #[error("unknown signing key id: {0}")]
    UnknownKeyId(String),
    #[error("JWT signature verification failed")]
    SignatureInvalid,
    #[error("trust domain mismatch: expected {expected}, got {actual}")]
    TrustDomainMismatch { expected: String, actual: String },
    #[error("audience mismatch: expected {expected}")]
    AudienceMismatch { expected: String },
    #[error("JWT-SVID has expired")]
    Expired,
    #[error("JWT-SVID is not yet valid")]
    NotYetValid,
    #[error("JWT-SVID lifetime {actual_secs}s exceeds maximum {max_secs}s")]
    LifetimeExceeded { max_secs: i64, actual_secs: i64 },
    #[error("invalid SVID source configuration: {0}")]
    InvalidSource(String),
    #[error("SVID source unavailable: {0}")]
    SourceUnavailable(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn test_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    #[test]
    fn parses_and_rejects_spiffe_ids() {
        let id = SpiffeId::k8s_service_account("codetether.io", "a2a-system", "worker").unwrap();
        assert_eq!(id.trust_domain(), "codetether.io");
        assert_eq!(id.path(), "/ns/a2a-system/sa/worker");
        assert!(SpiffeId::parse("https://codetether.io/a").is_err());
        assert!(SpiffeId::parse("spiffe://codetether.io/../evil").is_err());
        assert!(SpiffeId::parse("spiffe://UPPER.IO/a").is_err());
        assert!(SpiffeId::parse("spiffe://codetether.io/trailing/").is_err());
    }

    #[test]
    fn verifies_spiffe_jwt_svid_without_iss_claim() {
        let sk = test_key();
        let mut bundle = TrustBundle::new("codetether.io");
        bundle.insert("k1", sk.verifying_key());

        let claims = JwtSvidClaims {
            sub: "spiffe://codetether.io/ns/dev/sa/agent".into(),
            aud: Audience::Single("https://auth.example.com/realms/agents".into()),
            exp: 1_700_000_300,
            iat: Some(1_700_000_000),
            nbf: None,
            iss: None, // SPIFFE JWT-SVIDs omit `iss`
            jti: Some("svid-1".into()),
        };
        let token = sign_jwt_svid(&sk, "k1", &claims).unwrap();
        let verifier = SvidVerifier::new(bundle, "https://auth.example.com/realms/agents");
        let verified = verifier.verify(&token, 1_700_000_100).unwrap();
        assert_eq!(verified.spiffe_id.uri(), "spiffe://codetether.io/ns/dev/sa/agent");
    }

    #[test]
    fn rejects_excessive_svid_lifetime() {
        let sk = test_key();
        let mut bundle = TrustBundle::new("codetether.io");
        bundle.insert("k1", sk.verifying_key());

        let claims = JwtSvidClaims {
            sub: "spiffe://codetether.io/ns/dev/sa/agent".into(),
            aud: Audience::Single("https://auth.example.com/realms/agents".into()),
            exp: 1_700_003_600,
            iat: Some(1_700_000_000),
            nbf: None,
            iss: None,
            jti: None,
        };
        let token = sign_jwt_svid(&sk, "k1", &claims).unwrap();
        let verifier = SvidVerifier::new(bundle, "https://auth.example.com/realms/agents");
        assert!(matches!(
            verifier.verify(&token, 1_700_000_100),
            Err(Error::LifetimeExceeded { .. })
        ));
    }

    #[test]
    fn jwk_thumbprint_is_deterministic() {
        let sk = test_key();
        let jwk = Ed25519Jwk::from_verifying_key(&sk.verifying_key(), Some("k1".into()));
        let t1 = jwk.thumbprint_sha256().unwrap();
        let t2 = jwk.thumbprint_sha256().unwrap();
        assert_eq!(t1, t2);
        assert_eq!(t1.len(), 43); // 32 bytes base64url without padding
    }

    #[test]
    fn validates_workload_socket_uri() {
        let sock = WorkloadSocketPath::parse("unix:///spiffe-workload-api/spire-agent.sock").unwrap();
        assert_eq!(sock.as_path().to_str(), Some("/spiffe-workload-api/spire-agent.sock"));
        assert!(WorkloadSocketPath::parse("unix://relative.sock").is_err());
        assert!(WorkloadSocketPath::parse("http://localhost:8080").is_err());
    }
}
