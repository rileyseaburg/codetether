//! Secretless OAuth 2.1 federated SPIFFE client authentication and RFC 9449 DPoP.

pub mod assertion;
pub mod dpop;
pub mod replay;

pub use assertion::{
    CLIENT_ASSERTION_TYPE_JWT_SPIFFE, OAuthToken, SpiffeTokenRequest, SpiffeTokenRequestBuilder,
};
pub use dpop::{
    DEFAULT_DPOP_CLOCK_SKEW_SECS, DEFAULT_DPOP_MAX_AGE_SECS, DPOP_TYP, DpopSigner, DpopVerifier,
    VerifiedDpop, access_token_hash, strip_query_and_fragment,
};
pub use replay::{InMemoryReplayGuard, ReplayGuard};

use thiserror::Error;

/// Errors produced by `tether-id-oauth21`.
#[derive(Debug, Error)]
pub enum Error {
    #[error("SPIFFE error: {0}")]
    Spiffe(#[from] tether_id_spiffe::Error),
    #[error("invalid token endpoint: {0}")]
    InvalidEndpoint(String),
    #[error("invalid client assertion: {0}")]
    InvalidAssertion(String),
    #[error("invalid OAuth token response: {0}")]
    InvalidTokenResponse(String),
    #[error("invalid DPoP proof: {0}")]
    InvalidDpop(String),
    #[error("DPoP signature verification failed")]
    DpopSignatureInvalid,
    #[error("DPoP proof does not match expected key thumbprint (cnf.jkt)")]
    DpopBindingMismatch,
    #[error("DPoP request binding mismatch: {0}")]
    DpopRequestMismatch(String),
    #[error("DPoP proof expired or issued in the future")]
    DpopExpiredOrFuture,
    #[error("DPoP access token hash (ath) mismatch")]
    DpopAthMismatch,
    #[error("DPoP proof replay detected")]
    DpopReplay,
    #[error("internal error: {0}")]
    Internal(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use zeroize::Zeroizing;

    #[test]
    fn builds_secretless_spiffe_client_assertion_without_client_id() {
        let req = SpiffeTokenRequestBuilder::new(
            "https://auth.example.com/realms/agents/protocol/openid-connect/token",
            Zeroizing::new("eyJ.eyJ.sig".to_string()),
        )
        .unwrap()
        .scope("tasks:write")
        .build();

        assert!(req.form_body.contains("grant_type=client_credentials"));
        assert!(req.form_body.contains(
            "client_assertion_type=urn%3Aietf%3Aparams%3Aoauth%3Aclient-assertion-type%3Ajwt-spiffe"
        ));
        assert!(req.form_body.contains("client_assertion=eyJ.eyJ.sig"));
        assert!(!req.form_body.contains("client_id="));
        assert!(!req.form_body.contains("client_secret="));
    }

    #[test]
    fn dpop_roundtrip_and_replay_protection() {
        let signer = DpopSigner::from_signing_key(SigningKey::from_bytes(&[9u8; 32])).unwrap();
        let access_token = "eyJhbGciOiJFZERTQSJ9.eyJzdWIiOiJhZ2VudCJ9.sig";
        let proof = signer
            .create_proof(
                "POST",
                "https://api.example.com/v1/boards?foo=bar",
                1_700_000_000,
                "jti-unique-1",
                Some(access_token),
                None,
            )
            .unwrap();

        let verifier = DpopVerifier::default();
        let guard = InMemoryReplayGuard::new();

        let verified = verifier
            .verify(
                &proof,
                "POST",
                "https://api.example.com/v1/boards",
                1_700_000_010,
                Some(access_token),
                Some(signer.jkt()),
                Some(&guard),
            )
            .unwrap();
        assert_eq!(verified.jkt, signer.jkt());

        // Second use of the same proof must be rejected as replay.
        let replay = verifier.verify(
            &proof,
            "POST",
            "https://api.example.com/v1/boards",
            1_700_000_011,
            Some(access_token),
            Some(signer.jkt()),
            Some(&guard),
        );
        assert!(matches!(replay, Err(Error::DpopReplay)));
    }

    #[test]
    fn dpop_rejects_wrong_access_token_or_method() {
        let signer = DpopSigner::from_signing_key(SigningKey::from_bytes(&[3u8; 32])).unwrap();
        let proof = signer
            .create_proof("GET", "https://api.example.com/v1/tasks", 1_700_000_000, "j1", Some("tok-a"), None)
            .unwrap();
        let verifier = DpopVerifier::default();

        assert!(matches!(
            verifier.verify(&proof, "POST", "https://api.example.com/v1/tasks", 1_700_000_005, Some("tok-a"), None, None),
            Err(Error::DpopRequestMismatch(_))
        ));
        assert!(matches!(
            verifier.verify(&proof, "GET", "https://api.example.com/v1/tasks", 1_700_000_005, Some("tok-b"), None, None),
            Err(Error::DpopAthMismatch)
        ));
    }
}
