//! Live async OAuth 2.1 secretless SPIFFE token exchange client with RFC 9449 DPoP & nonce retry.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, RequestBuilder};
use tether_id_oauth21::{DpopSigner, OAuthToken, SpiffeTokenRequestBuilder};
use tether_id_spiffe::SvidSource;
use tokio::sync::Mutex;

use crate::Error;

const REFRESH_SKEW_SECS: u64 = 30;

struct CachedToken {
    token: OAuthToken,
    expires_at_secs: u64,
}

/// Async OAuth 2.1 client that exchanges a SPIFFE JWT-SVID for a DPoP-bound access token
/// (with automatic RFC 9449 `DPoP-Nonce` retry) and signs outbound HTTP requests.
pub struct OAuth21TokenClient<S: SvidSource> {
    http: Client,
    token_endpoint: String,
    svid_source: S,
    dpop_signer: DpopSigner,
    scopes: Vec<String>,
    cache: Mutex<Option<CachedToken>>,
    nonce: Mutex<Option<String>>,
    jti_seq: AtomicU64,
}

impl<S: SvidSource> OAuth21TokenClient<S> {
    /// Create a new secretless OAuth 2.1 + DPoP token client.
    pub fn new(
        http: Client,
        token_endpoint: impl Into<String>,
        svid_source: S,
        dpop_signer: DpopSigner,
    ) -> Self {
        Self {
            http,
            token_endpoint: token_endpoint.into(),
            svid_source,
            dpop_signer,
            scopes: Vec::new(),
            cache: Mutex::new(None),
            nonce: Mutex::new(None),
            jti_seq: AtomicU64::new(1),
        }
    }

    /// Configure requested OAuth scopes.
    pub fn with_scopes(mut self, scopes: Vec<String>) -> Self {
        self.scopes = scopes;
        self
    }

    /// Public DPoP key thumbprint (`cnf.jkt`).
    pub fn jkt(&self) -> &str {
        self.dpop_signer.jkt()
    }

    /// Return a cached non-expired access token or perform a fresh `jwt-spiffe` exchange.
    pub async fn access_token(&self) -> Result<OAuthToken, Error> {
        let now = now_unix_secs()?;
        {
            let guard = self.cache.lock().await;
            if let Some(cached) = guard.as_ref() {
                if cached.expires_at_secs > now + REFRESH_SKEW_SECS {
                    return Ok(cached.token.clone());
                }
            }
        }
        let fresh = self.exchange_with_nonce_retry(now).await?;
        let expires_at_secs = now.saturating_add(fresh.expires_in);
        let mut guard = self.cache.lock().await;
        *guard = Some(CachedToken {
            token: fresh.clone(),
            expires_at_secs,
        });
        Ok(fresh)
    }

    /// Attach `Authorization: DPoP <token>` (or `Bearer`) and a fresh `DPoP: <proof>` header
    /// to an outbound `reqwest::RequestBuilder`.
    pub async fn authorize_request(
        &self,
        mut builder: RequestBuilder,
        method: &str,
        url: &str,
    ) -> Result<RequestBuilder, Error> {
        let token = self.access_token().await?;
        let now = now_unix_secs()? as i64;
        if token.is_dpop_bound() {
            let nonce = self.nonce.lock().await.clone();
            let jti = self.next_jti(now);
            let proof = self.dpop_signer.create_proof(
                method,
                url,
                now,
                &jti,
                Some(token.access_token.as_str()),
                nonce.as_deref(),
            )?;
            builder = builder
                .header(AUTHORIZATION, format!("DPoP {}", token.access_token.as_str()))
                .header("DPoP", proof);
        } else {
            builder = builder.header(
                AUTHORIZATION,
                format!("Bearer {}", token.access_token.as_str()),
            );
        }
        Ok(builder)
    }

    async fn exchange_with_nonce_retry(&self, now: u64) -> Result<OAuthToken, Error> {
        let initial_nonce = self.nonce.lock().await.clone();
        match self.exchange_once(now, initial_nonce.as_deref()).await {
            Ok(tok) => Ok(tok),
            Err(Error::DpopNonceRequired(new_nonce)) => {
                *self.nonce.lock().await = Some(new_nonce.clone());
                self.exchange_once(now, Some(&new_nonce)).await
            }
            Err(other) => Err(other),
        }
    }

    async fn exchange_once(&self, now: u64, nonce: Option<&str>) -> Result<OAuthToken, Error> {
        let svid = self.svid_source.fetch_jwt_svid()?;
        let jti = self.next_jti(now as i64);
        let dpop_proof = self.dpop_signer.create_proof(
            "POST",
            &self.token_endpoint,
            now as i64,
            &jti,
            None,
            nonce,
        )?;

        let mut req_builder = SpiffeTokenRequestBuilder::new(&self.token_endpoint, svid)?;
        for scope in &self.scopes {
            req_builder = req_builder.scope(scope.clone());
        }
        let prepared = req_builder.dpop_proof(dpop_proof).build();

        let mut http_req = self
            .http
            .post(&prepared.token_endpoint)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(prepared.form_body.to_string());
        if let Some(proof) = &prepared.dpop_proof {
            http_req = http_req.header("DPoP", proof);
        }

        let resp = http_req.send().await?;
        let status = resp.status();
        let dpop_nonce_hdr = resp
            .headers()
            .get("DPoP-Nonce")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await?;

        if let Some(ref fresh_nonce) = dpop_nonce_hdr {
            *self.nonce.lock().await = Some(fresh_nonce.clone());
        }

        if status.is_success() {
            return Ok(OAuthToken::from_json(&body)?);
        }

        if status.as_u16() == 400 && body.contains("use_dpop_nonce") {
            if let Some(fresh_nonce) = dpop_nonce_hdr {
                return Err(Error::DpopNonceRequired(fresh_nonce));
            }
        }

        Err(Error::HttpStatus {
            status: status.as_u16(),
            body,
        })
    }

    fn next_jti(&self, now: i64) -> String {
        let seq = self.jti_seq.fetch_add(1, Ordering::Relaxed);
        format!("tether-{now}-{seq}")
    }
}

fn now_unix_secs() -> Result<u64, Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|e| Error::Clock(e.to_string()))
}
