//! Fail-closed request verification for OAuth 2.1 + DPoP and SPIFFE JWT-SVID principals.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tether_id_oauth21::{DpopVerifier, ReplayGuard};
use tether_id_spiffe::{Audience, SpiffeId, SvidVerifier, TrustBundle};
use thiserror::Error;

/// Errors returned by `tether-id-verify`.
#[derive(Debug, Error)]
pub enum Error {
    #[error("missing or malformed Authorization header")]
    Unauthenticated,
    #[error("DPoP header is required for DPoP-bound access tokens")]
    MissingDpopHeader,
    #[error("invalid access token: {0}")]
    InvalidToken(String),
    #[error("access token signature verification failed")]
    SignatureInvalid,
    #[error("access token issuer mismatch")]
    IssuerMismatch,
    #[error("access token audience mismatch")]
    AudienceMismatch,
    #[error("access token expired or not yet valid")]
    TokenExpired,
    #[error("DPoP access token missing cnf.jkt confirmation claim")]
    MissingCnfJkt,
    #[error("SPIFFE verification failed: {0}")]
    Spiffe(#[from] tether_id_spiffe::Error),
    #[error("OAuth 2.1 / DPoP verification failed: {0}")]
    OAuth21(#[from] tether_id_oauth21::Error),
}

/// RFC 7800 / RFC 9449 confirmation claim (`cnf.jkt`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmationClaim {
    pub jkt: String,
}

/// OAuth 2.1 access token claims issued for an agent workload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthAccessClaims {
    pub iss: String,
    pub sub: String,
    pub aud: Audience,
    pub exp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cnf: Option<ConfirmationClaim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spiffe_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    typ: Option<String>,
    #[serde(default)]
    kid: Option<String>,
}

/// Mint an EdDSA-signed OAuth 2.1 access token (for tests and local auth servers).
pub fn sign_oauth_access_token(
    signing_key: &SigningKey,
    kid: &str,
    claims: &OAuthAccessClaims,
) -> Result<String, Error> {
    let header = JwtHeader {
        alg: "EdDSA".into(),
        typ: Some("at+jwt".into()),
        kid: Some(kid.into()),
    };
    let h_b64 = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&header).map_err(|e| Error::InvalidToken(e.to_string()))?);
    let p_b64 = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(claims).map_err(|e| Error::InvalidToken(e.to_string()))?);
    let signing_input = format!("{h_b64}.{p_b64}");
    let sig = signing_key.sign(signing_input.as_bytes());
    let s_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    Ok(format!("{signing_input}.{s_b64}"))
}

/// Canonical verified principal ready for authorization (OPA, Cedar, RBAC).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedPrincipal {
    pub auth_source: String,
    pub subject: String,
    pub spiffe_id: Option<SpiffeId>,
    pub tenant_id: Option<String>,
    pub roles: Vec<String>,
    pub jkt: Option<String>,
    pub exp: i64,
}

impl VerifiedPrincipal {
    /// Build a canonical OPA policy evaluation input document.
    pub fn to_opa_input(
        &self,
        permission: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Value {
        json!({
            "principal": {
                "auth_source": self.auth_source,
                "subject": self.subject,
                "spiffe_id": self.spiffe_id.as_ref().map(SpiffeId::uri),
                "tenant_id": self.tenant_id,
                "roles": self.roles,
                "jkt": self.jkt,
            },
            "action": permission,
            "resource": {
                "type": resource_type,
                "id": resource_id,
                "tenant_id": self.tenant_id,
            }
        })
    }
}

/// Configuration for verifying OAuth 2.1 + DPoP access tokens.
#[derive(Clone, Debug)]
pub struct OAuthDpopConfig {
    pub issuer: String,
    pub audience: String,
    pub external_origin: String,
    pub jwks: TrustBundle,
    pub clock_skew_secs: i64,
}

/// Minimal transport-agnostic view of an incoming HTTP request.
#[derive(Clone, Debug)]
pub struct IncomingRequest<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub authorization: Option<&'a str>,
    pub dpop: Option<&'a str>,
}

/// Fail-closed verifier supporting OAuth 2.1 + DPoP and/or direct SPIFFE JWT-SVIDs.
pub struct RequestVerifier<'a> {
    oauth_dpop: Option<OAuthDpopConfig>,
    spiffe_svid: Option<SvidVerifier>,
    dpop_verifier: DpopVerifier,
    replay_guard: Option<&'a dyn ReplayGuard>,
}

impl<'a> RequestVerifier<'a> {
    pub fn new() -> Self {
        Self {
            oauth_dpop: None,
            spiffe_svid: None,
            dpop_verifier: DpopVerifier::default(),
            replay_guard: None,
        }
    }

    pub fn with_oauth_dpop(mut self, config: OAuthDpopConfig) -> Self {
        self.oauth_dpop = Some(config);
        self
    }

    pub fn with_spiffe_svid(mut self, verifier: SvidVerifier) -> Self {
        self.spiffe_svid = Some(verifier);
        self
    }

    pub fn with_replay_guard(mut self, guard: &'a dyn ReplayGuard) -> Self {
        self.replay_guard = Some(guard);
        self
    }

    /// Authenticate an incoming HTTP request at UTC timestamp `now_secs`.
    pub fn verify(
        &self,
        req: &IncomingRequest<'_>,
        now_secs: i64,
    ) -> Result<VerifiedPrincipal, Error> {
        let auth_header = req
            .authorization
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(Error::Unauthenticated)?;

        if let Some(token) = strip_scheme(auth_header, "DPoP") {
            let cfg = self.oauth_dpop.as_ref().ok_or(Error::Unauthenticated)?;
            let proof = req
                .dpop
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or(Error::MissingDpopHeader)?;
            return self.verify_dpop_request(cfg, token, proof, req.method, req.path, now_secs);
        }

        if let Some(token) = strip_scheme(auth_header, "Bearer") {
            let svid_verifier = self.spiffe_svid.as_ref().ok_or(Error::Unauthenticated)?;
            let verified = svid_verifier.verify(token, now_secs)?;
            return Ok(VerifiedPrincipal {
                auth_source: "spiffe".into(),
                subject: verified.spiffe_id.uri().to_string(),
                spiffe_id: Some(verified.spiffe_id),
                tenant_id: None,
                roles: vec!["a2a-agent".into()],
                jkt: None,
                exp: verified.exp,
            });
        }

        Err(Error::Unauthenticated)
    }

    fn verify_dpop_request(
        &self,
        cfg: &OAuthDpopConfig,
        token: &str,
        proof: &str,
        method: &str,
        path: &str,
        now_secs: i64,
    ) -> Result<VerifiedPrincipal, Error> {
        let mut parts = token.split('.');
        let (Some(h_b64), Some(p_b64), Some(s_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(Error::InvalidToken("access token must have 3 parts".into()));
        };

        let header_bytes = URL_SAFE_NO_PAD
            .decode(h_b64)
            .map_err(|_| Error::InvalidToken("invalid header base64url".into()))?;
        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|e| Error::InvalidToken(format!("invalid header JSON: {e}")))?;
        if header.alg != "EdDSA" {
            return Err(Error::InvalidToken(format!("unsupported alg {}", header.alg)));
        }
        let kid = header
            .kid
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| Error::InvalidToken("missing kid".into()))?;
        let vk = cfg
            .jwks
            .get(&kid)
            .ok_or_else(|| Error::InvalidToken(format!("unknown kid {kid}")))?;

        let sig_bytes = URL_SAFE_NO_PAD
            .decode(s_b64)
            .map_err(|_| Error::InvalidToken("invalid signature base64url".into()))?;
        let signature = Signature::from_slice(&sig_bytes).map_err(|_| Error::SignatureInvalid)?;
        let signing_input = format!("{h_b64}.{p_b64}");
        vk.verify(signing_input.as_bytes(), &signature)
            .map_err(|_| Error::SignatureInvalid)?;

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(p_b64)
            .map_err(|_| Error::InvalidToken("invalid payload base64url".into()))?;
        let claims: OAuthAccessClaims = serde_json::from_slice(&payload_bytes)
            .map_err(|e| Error::InvalidToken(format!("invalid claims JSON: {e}")))?;

        if claims.iss != cfg.issuer {
            return Err(Error::IssuerMismatch);
        }
        if !claims.aud.contains(&cfg.audience) {
            return Err(Error::AudienceMismatch);
        }
        if claims.exp <= now_secs - cfg.clock_skew_secs {
            return Err(Error::TokenExpired);
        }
        if let Some(iat) = claims.iat {
            if iat > now_secs + cfg.clock_skew_secs {
                return Err(Error::TokenExpired);
            }
        }
        let expected_jkt = claims
            .cnf
            .as_ref()
            .map(|c| c.jkt.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or(Error::MissingCnfJkt)?;

        let canonical_htu = format!(
            "{}{}",
            cfg.external_origin.trim_end_matches('/'),
            if path.starts_with('/') {
                path.to_string()
            } else {
                format!("/{path}")
            }
        );

        let verified_dpop = self.dpop_verifier.verify(
            proof,
            method,
            &canonical_htu,
            now_secs,
            Some(token),
            Some(expected_jkt),
            self.replay_guard,
        )?;

        let spiffe_id = match &claims.spiffe_id {
            Some(raw) => Some(SpiffeId::parse(raw)?),
            None => None,
        };

        Ok(VerifiedPrincipal {
            auth_source: "oauth21_dpop".into(),
            subject: claims.sub,
            spiffe_id,
            tenant_id: claims.tenant_id,
            roles: claims.roles,
            jkt: Some(verified_dpop.jkt),
            exp: claims.exp,
        })
    }
}

impl Default for RequestVerifier<'_> {
    fn default() -> Self {
        Self::new()
    }
}

fn strip_scheme<'a>(header: &'a str, scheme: &str) -> Option<&'a str> {
    let (prefix, rest) = header.split_once(' ')?;
    if prefix.eq_ignore_ascii_case(scheme) {
        let token = rest.trim();
        (!token.is_empty()).then_some(token)
    } else {
        None
    }
}
