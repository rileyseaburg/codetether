//! Async JWKS trust-bundle fetcher for SPIRE OIDC discovery (`/keys`) and Keycloak (`/certs`).

use reqwest::Client;
use tether_id_spiffe::TrustBundle;

use crate::Error;

/// Fetch a JWKS JSON document from `jwks_uri` and build a [`TrustBundle`].
pub async fn fetch_trust_bundle(
    http: &Client,
    trust_domain: impl Into<String>,
    jwks_uri: &str,
) -> Result<TrustBundle, Error> {
    let resp = http.get(jwks_uri).send().await?;
    let status = resp.status();
    let body = resp.text().await?;
    if !status.is_success() {
        return Err(Error::HttpStatus {
            status: status.as_u16(),
            body,
        });
    }
    Ok(TrustBundle::from_jwks_json(trust_domain, &body)?)
}
