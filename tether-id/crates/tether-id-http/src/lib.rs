//! Async HTTP adapters for `tether-id` (OAuth 2.1 + DPoP, SCIM 2.0, JWKS discovery).

pub mod jwks;
pub mod oauth;
pub mod scim;

pub use jwks::fetch_trust_bundle;
pub use oauth::OAuth21TokenClient;
pub use scim::ScimHttpClient;

use thiserror::Error;

/// Errors returned by `tether-id-http`.
#[derive(Debug, Error)]
pub enum Error {
    #[error("HTTP transport error: {0}")]
    Reqwest(#[from] reqwest::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("SPIFFE error: {0}")]
    Spiffe(#[from] tether_id_spiffe::Error),
    #[error("OAuth 2.1 error: {0}")]
    OAuth21(#[from] tether_id_oauth21::Error),
    #[error("SCIM error: {0}")]
    Scim(#[from] tether_id_scim::Error),
    #[error("authorization server requires DPoP-Nonce retry")]
    DpopNonceRequired(String),
    #[error("remote HTTP error {status}: {body}")]
    HttpStatus { status: u16, body: String },
    #[error("existing SCIM resource missing id")]
    MissingScimId,
    #[error("system clock error: {0}")]
    Clock(String),
}
