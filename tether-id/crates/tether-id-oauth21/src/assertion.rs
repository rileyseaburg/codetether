//! Secretless OAuth 2.1 federated client authentication using SPIFFE JWT-SVIDs.

use serde::Deserialize;
use zeroize::Zeroizing;

use crate::Error;

/// IETF client assertion type URN for SPIFFE JWT-SVID federated client auth.
pub const CLIENT_ASSERTION_TYPE_JWT_SPIFFE: &str =
    "urn:ietf:params:oauth:client-assertion-type:jwt-spiffe";

/// Prepared OAuth 2.1 `client_credentials` token exchange request.
///
/// Per the Keycloak + SPIRE federated client contract, this specifically omits
/// `client_id` and never falls back to a `client_secret`.
#[derive(Clone)]
pub struct SpiffeTokenRequest {
    pub token_endpoint: String,
    pub form_body: Zeroizing<String>,
    pub dpop_proof: Option<String>,
}

impl std::fmt::Debug for SpiffeTokenRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpiffeTokenRequest")
            .field("token_endpoint", &self.token_endpoint)
            .field("form_body", &"<redacted>")
            .field("has_dpop_proof", &self.dpop_proof.is_some())
            .finish()
    }
}

/// Builder for a secretless SPIFFE OAuth 2.1 token exchange request.
pub struct SpiffeTokenRequestBuilder {
    token_endpoint: String,
    jwt_svid: Zeroizing<String>,
    scopes: Vec<String>,
    dpop_proof: Option<String>,
}

impl SpiffeTokenRequestBuilder {
    /// Start building a token exchange request for `token_endpoint` using `jwt_svid`.
    pub fn new(token_endpoint: impl Into<String>, jwt_svid: Zeroizing<String>) -> Result<Self, Error> {
        let token_endpoint = token_endpoint.into();
        if !(token_endpoint.starts_with("https://") || token_endpoint.starts_with("http://127.0.0.1")) {
            return Err(Error::InvalidEndpoint(
                "token endpoint must use https:// (or loopback http://127.0.0.1 for local dev)".into(),
            ));
        }
        if jwt_svid.trim().is_empty() {
            return Err(Error::InvalidAssertion("JWT-SVID assertion is empty".into()));
        }
        Ok(Self {
            token_endpoint,
            jwt_svid,
            scopes: Vec::new(),
            dpop_proof: None,
        })
    }

    /// Add an OAuth scope to request.
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        let s = scope.into();
        if !s.trim().is_empty() {
            self.scopes.push(s);
        }
        self
    }

    /// Attach an RFC 9449 DPoP proof header to request a DPoP-bound access token.
    pub fn dpop_proof(mut self, proof: impl Into<String>) -> Self {
        self.dpop_proof = Some(proof.into());
        self
    }

    /// Encode the `application/x-www-form-urlencoded` body.
    pub fn build(self) -> SpiffeTokenRequest {
        let mut pairs = vec![
            ("grant_type", "client_credentials".to_string()),
            (
                "client_assertion_type",
                CLIENT_ASSERTION_TYPE_JWT_SPIFFE.to_string(),
            ),
            ("client_assertion", self.jwt_svid.trim().to_string()),
        ];
        if !self.scopes.is_empty() {
            pairs.push(("scope", self.scopes.join(" ")));
        }
        let encoded = pairs
            .into_iter()
            .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(&v)))
            .collect::<Vec<_>>()
            .join("&");

        SpiffeTokenRequest {
            token_endpoint: self.token_endpoint,
            form_body: Zeroizing::new(encoded),
            dpop_proof: self.dpop_proof,
        }
    }
}

/// Parsed OAuth 2.1 token response keeping the access token in zeroized memory.
#[derive(Clone)]
pub struct OAuthToken {
    pub access_token: Zeroizing<String>,
    pub token_type: String,
    pub expires_in: u64,
    pub scope: Option<String>,
}

impl std::fmt::Debug for OAuthToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthToken")
            .field("access_token", &"<redacted>")
            .field("token_type", &self.token_type)
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .finish()
    }
}

#[derive(Deserialize)]
struct TokenResponseWire {
    access_token: String,
    token_type: String,
    expires_in: u64,
    #[serde(default)]
    scope: Option<String>,
}

impl OAuthToken {
    /// Parse a JSON token response from an OAuth 2.1 authorization server.
    pub fn from_json(body: &str) -> Result<Self, Error> {
        let wire: TokenResponseWire = serde_json::from_str(body)
            .map_err(|e| Error::InvalidTokenResponse(format!("malformed JSON: {e}")))?;
        if wire.access_token.trim().is_empty() {
            return Err(Error::InvalidTokenResponse("empty access_token".into()));
        }
        if wire.expires_in == 0 {
            return Err(Error::InvalidTokenResponse("expires_in must be > 0".into()));
        }
        Ok(Self {
            access_token: Zeroizing::new(wire.access_token),
            token_type: wire.token_type,
            expires_in: wire.expires_in,
            scope: wire.scope,
        })
    }

    /// True if the authorization server bound this token to a DPoP key.
    pub fn is_dpop_bound(&self) -> bool {
        self.token_type.eq_ignore_ascii_case("DPoP")
    }
}

fn form_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(hex_upper(byte >> 4));
                out.push(hex_upper(byte & 0x0f));
            }
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'A' + (nibble - 10)) as char,
    }
}
