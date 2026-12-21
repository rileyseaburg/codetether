//! # tether-id
//!
//! Secretless agentic identity for Rust combining:
//! - [`spiffe`] (`tether-id-spiffe`): SPIFFE ID parsing, rotating JWT-SVID sources, Ed25519 trust bundles
//! - [`oauth21`] (`tether-id-oauth21`): Secretless OAuth 2.1 `jwt-spiffe` client-assertion exchange and RFC 9449 DPoP
//! - [`scim`] (`tether-id-scim`): Automatic SCIM 2.0 registration/reconciliation of cryptographic agent identities
//! - [`verify`] (`tether-id-verify`): Fail-closed server verifier emitting canonical principals and OPA policy inputs

#[cfg(feature = "http")]
pub use tether_id_http as http;
pub use tether_id_oauth21 as oauth21;
pub use tether_id_scim as scim;
pub use tether_id_spiffe as spiffe;
pub use tether_id_verify as verify;
