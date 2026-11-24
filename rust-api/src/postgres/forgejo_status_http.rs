//! Status intake requires matching webhook and repair-worker enrollment.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::failure,
    forgejo_issue_inbox::Binding,
    forgejo_webhook::reply,
};
use crate::{
    forgejo::{config::Config, status_event::Event, webhook_config::Repository},
    http::{Header, Request, Response},
};
pub(super) fn handle<A: Authenticate>(
    runtime: &Runtime<A>,
    event: &Event,
    webhook: &Repository,
    loaded: Result<Option<Config>, String>,
) -> Response {
    let config = match loaded {
        Ok(Some(config)) => config,
        Ok(None) => return reply(false, false, "status-remediation-disabled"),
        Err(_) => return failure(503, "forgejo_status_configuration_unavailable"),
    };
    let Some(job) = config
        .statuses
        .iter()
        .find(|job| job.repository == event.repository())
    else {
        return reply(false, false, "status-remediation-disabled");
    };
    if job.tenant != webhook.tenant
        || job.workspace != webhook.workspace
        || job.worker != webhook.worker
        || job.model != webhook.model
    {
        return failure(403, "forgejo_status_enrollment_mismatch");
    }
    let Ok(token) = crate::forgejo::config::read(&config.service_token, 4096) else {
        return failure(503, "forgejo_status_credential_unavailable");
    };
    let token = token.trim();
    if token.is_empty() || token.chars().any(char::is_control) {
        return failure(503, "forgejo_status_credential_unavailable");
    }
    let credential = Request {
        method: "POST".into(),
        target: super::forgejo_webhook::PATH.into(),
        headers: vec![Header {
            name: "Authorization".into(),
            value: format!("Bearer {token}").into_bytes(),
        }],
        body: vec![],
        trailers: vec![],
    };
    let binding = Binding {
        tenant: &job.tenant,
        repository: &job.repository,
        workspace: &job.workspace,
        worker: &job.worker,
        model: &job.model,
    };
    match runtime.accept_forgejo_status(&binding, event, true, &credential) {
        Ok(created) => reply(true, !created, if created { "queued" } else { "duplicate" }),
        Err(Error::Forbidden) => failure(403, "forgejo_intake_forbidden"),
        Err(Error::Conflict) => failure(409, "forgejo_enrollment_conflict"),
        Err(Error::Invalid) => failure(400, "invalid_webhook_event"),
        Err(_) => failure(503, "forgejo_intake_unavailable"),
    }
}
