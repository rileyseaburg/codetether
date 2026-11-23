//! Public signed webhook route. Acknowledgement means durable intake only.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{failure, no_store},
    forgejo_review_inbox::Binding,
};
use crate::{
    forgejo::{webhook, webhook_config::Config},
    http::{Header, Request, Response},
    json::{Object, Value},
};
pub const PATH: &str = "/v1/webhooks/forgejo";
pub fn from_env<A: Authenticate>(runtime: &Runtime<A>, request: &Request) -> Response {
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.target != PATH {
        return failure(400, "invalid_webhook_target");
    }
    let Ok(path) = std::env::var("CODETETHER_FORGEJO_WEBHOOK_FILE") else {
        return failure(503, "forgejo_webhook_not_configured");
    };
    let Ok(config) = Config::load(std::path::Path::new(&path)) else {
        return failure(503, "forgejo_webhook_configuration_unavailable");
    };
    handle(runtime, request, &config)
}
pub fn handle<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    config: &Config,
) -> Response {
    if request.method != "POST" || request.target != PATH {
        return failure(400, "invalid_webhook_request");
    }
    let Ok(secret) = crate::forgejo::config::read(&config.signing_secret, 4096) else {
        return failure(503, "forgejo_webhook_secret_unavailable");
    };
    let secret = secret.trim();
    let event = match webhook::verify(request, secret.as_bytes()) {
        Ok(Some(event)) => event,
        Ok(None) => return reply(false, false, "ignored"),
        Err(webhook::Error::Signature) => return failure(401, "invalid_webhook_signature"),
        Err(webhook::Error::Configuration) => {
            return failure(503, "forgejo_webhook_secret_unavailable");
        }
        Err(webhook::Error::Limit) => return failure(413, "webhook_too_large"),
        Err(webhook::Error::Invalid) => return failure(400, "invalid_webhook_event"),
    };
    let Some(repo) = config
        .repositories
        .iter()
        .find(|r| r.repository == event.repository())
    else {
        return failure(403, "repository_not_enrolled");
    };
    let Ok(token) = crate::forgejo::config::read(&config.service_token, 4096) else {
        return failure(503, "forgejo_service_unavailable");
    };
    let token = token.trim();
    if token.is_empty() || token.chars().any(char::is_control) {
        return failure(503, "forgejo_service_unavailable");
    }
    let credential = Request {
        method: "POST".into(),
        target: PATH.into(),
        headers: vec![Header {
            name: "Authorization".into(),
            value: format!("Bearer {token}").into_bytes(),
        }],
        trailers: vec![],
        body: vec![],
    };
    let binding = Binding {
        tenant: &repo.tenant,
        repository: &repo.repository,
        workspace: &repo.workspace,
        worker: &repo.worker,
        model: &repo.model,
    };
    match runtime.accept_forgejo_review_event(&binding, request, secret.as_bytes(), &credential) {
        Ok(Some(created)) => reply(true, !created, if created { "queued" } else { "duplicate" }),
        Ok(None) => reply(false, false, "ignored"),
        Err(Error::Forbidden) => failure(403, "forgejo_intake_forbidden"),
        Err(Error::Conflict) => failure(409, "forgejo_enrollment_conflict"),
        Err(Error::Invalid) => failure(400, "invalid_webhook_event"),
        Err(_) => failure(503, "forgejo_intake_unavailable"),
    }
}
fn reply(accepted: bool, duplicate: bool, reason: &str) -> Response {
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("accepted".into(), Value::Bool(accepted)),
            ("duplicate".into(), Value::Bool(duplicate)),
            ("reason".into(), Value::String(reason.into())),
        ])),
    ))
}
