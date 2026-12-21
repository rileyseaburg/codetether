//! Live async RFC 7644 SCIM 2.0 HTTP client and idempotent agent identity reconciler.

use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::json;
use tether_id_scim::{
    AgentCryptoIdentity, ReconcileOutcome, SCIM_AGENT_EXTENSION_SCHEMA, ScimAgentUser,
    ScimPatchOperation, ScimPatchRequest,
};

use crate::Error;

const SCIM_MEDIA_TYPE: &str = "application/scim+json";

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ScimListResponse {
    #[serde(default)]
    resources: Vec<ScimAgentUser>,
}

/// Async RFC 7644 SCIM 2.0 HTTP client for automatic agent cryptographic identity provisioning.
#[derive(Clone)]
pub struct ScimHttpClient {
    http: Client,
    base_url: String,
    bearer_token: Option<String>,
}

impl ScimHttpClient {
    /// Create a SCIM 2.0 client pointing at the SCIM base URL (e.g. `https://idp.example.com/scim/v2`).
    pub fn new(http: Client, base_url: impl Into<String>) -> Self {
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            bearer_token: None,
        }
    }

    /// Attach a bearer token for SCIM API authentication.
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    /// Look up an agent user by `externalId` via `GET /Users?filter=externalId eq "..."`.
    pub async fn find_by_external_id(&self, external_id: &str) -> Result<Option<ScimAgentUser>, Error> {
        let filter = format!("externalId eq \"{}\"", external_id.replace('"', "\\\""));
        let url = format!("{}/Users", self.base_url);
        let mut req = self
            .http
            .get(&url)
            .query(&[("filter", filter)])
            .header(ACCEPT, SCIM_MEDIA_TYPE);
        if let Some(tok) = &self.bearer_token {
            req = req.header(AUTHORIZATION, format!("Bearer {tok}"));
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(Error::HttpStatus {
                status: status.as_u16(),
                body,
            });
        }
        let list: ScimListResponse = serde_json::from_str(&body)?;
        Ok(list.resources.into_iter().next())
    }

    /// Create a SCIM 2.0 agent user via `POST /Users`.
    pub async fn create_user(&self, user: &ScimAgentUser) -> Result<ScimAgentUser, Error> {
        let url = format!("{}/Users", self.base_url);
        let mut req = self
            .http
            .post(&url)
            .header(CONTENT_TYPE, SCIM_MEDIA_TYPE)
            .header(ACCEPT, SCIM_MEDIA_TYPE)
            .json(user);
        if let Some(tok) = &self.bearer_token {
            req = req.header(AUTHORIZATION, format!("Bearer {tok}"));
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(Error::HttpStatus {
                status: status.as_u16(),
                body,
            });
        }
        Ok(serde_json::from_str(&body)?)
    }

    /// Patch a SCIM 2.0 agent user via `PATCH /Users/{id}`.
    pub async fn patch_user(
        &self,
        id: &str,
        patch: &ScimPatchRequest,
    ) -> Result<ScimAgentUser, Error> {
        let url = format!("{}/Users/{id}", self.base_url);
        let mut req = self
            .http
            .patch(&url)
            .header(CONTENT_TYPE, SCIM_MEDIA_TYPE)
            .header(ACCEPT, SCIM_MEDIA_TYPE)
            .json(patch);
        if let Some(tok) = &self.bearer_token {
            req = req.header(AUTHORIZATION, format!("Bearer {tok}"));
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(Error::HttpStatus {
                status: status.as_u16(),
                body,
            });
        }
        Ok(serde_json::from_str(&body)?)
    }

    /// Idempotently reconcile `identity` against the remote SCIM 2.0 server.
    pub async fn reconcile(&self, identity: &AgentCryptoIdentity) -> Result<ReconcileOutcome, Error> {
        let desired = ScimAgentUser::from_identity(identity);
        let Some(existing) = self.find_by_external_id(&desired.external_id).await? else {
            let created = self.create_user(&desired).await?;
            return Ok(ReconcileOutcome::Created(created));
        };

        let mut ops = Vec::new();
        if existing.display_name != desired.display_name {
            ops.push(ScimPatchOperation {
                op: "replace".into(),
                path: "displayName".into(),
                value: json!(desired.display_name),
            });
        }
        if existing.active != desired.active {
            ops.push(ScimPatchOperation {
                op: "replace".into(),
                path: "active".into(),
                value: json!(desired.active),
            });
        }
        if existing.agent != desired.agent {
            ops.push(ScimPatchOperation {
                op: "replace".into(),
                path: SCIM_AGENT_EXTENSION_SCHEMA.into(),
                value: serde_json::to_value(&desired.agent)?,
            });
        }

        if ops.is_empty() {
            return Ok(ReconcileOutcome::Unchanged(existing));
        }

        let id = existing.id.as_deref().ok_or(Error::MissingScimId)?;
        let updated = self.patch_user(id, &ScimPatchRequest::new(ops)).await?;
        Ok(ReconcileOutcome::Updated(updated))
    }
}
