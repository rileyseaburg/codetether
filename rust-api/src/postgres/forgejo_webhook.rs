//! Public signed webhook route. Acknowledgement means durable intake only.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{failure, no_store},
    forgejo_review_inbox::Binding,
};
use crate::{
    forgejo::{issue_event, webhook, webhook_config::Config},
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
    handle_with_status_configuration(
        runtime,
        request,
        config,
        crate::forgejo::config::Config::from_environment,
    )
}
/// The loader supplies trusted operator configuration, never webhook data.
pub fn handle_with_status_configuration<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    config: &Config,
    load: impl FnOnce() -> Result<Option<crate::forgejo::config::Config>, String>,
) -> Response {
    if request.method != "POST" || request.target != PATH {
        return failure(400, "invalid_webhook_request");
    }
    let Ok(secret) = crate::forgejo::config::read(&config.signing_secret, 4096) else {
        return failure(503, "forgejo_webhook_secret_unavailable");
    };
    let secret = secret.trim();
    enum Intake {
        Review(webhook::Event),
        Issue(issue_event::Event),
        Status(crate::forgejo::status_event::Event),
    }
    let parsed = (|| {
        if let Some(event) = webhook::verify(request, secret.as_bytes())? {
            return Ok(Some(Intake::Review(event)));
        }
        let bot = std::env::var("FORGEJO_BOT_USERNAME").unwrap_or_else(|_| "codetether".into());
        let aliases = std::env::var("CODETETHER_BOT_ALIASES").unwrap_or_default();
        let mentions = crate::github::mention::Mentions::new(&bot, &aliases);
        if let Some(event) = issue_event::verify(request, secret.as_bytes(), &mentions, &bot)? {
            return Ok(Some(Intake::Issue(event)));
        }
        crate::forgejo::status_event::verify(request, secret.as_bytes(), &mentions)
            .map(|event| event.map(Intake::Status))
    })();
    let event = match parsed {
        Ok(Some(event)) => event,
        Ok(None) => {
            let repo_name = crate::json::parse(std::str::from_utf8(&request.body).unwrap_or(""))
                .ok().and_then(|v| match v { Value::Object(root) => match root.get("repository") { Some(Value::Object(repo)) => match repo.get("full_name") { Some(Value::String(name)) => Some(name.clone()), _ => None }, _ => None }, _ => None });
            if let Some(repo) = repo_name.and_then(|name| config.repositories.iter().find(|r| r.repository == name)) {
                if super::forgejo_board_sync::webhook_bridge::project_signed_webhook(&runtime.database, &repo.tenant, &repo.repository, request).is_ok_and(|n| n > 0) { return reply(true, false, "board_synced"); }
            }
            return reply(false, false, "ignored");
        }
        Err(webhook::Error::Signature) => return failure(401, "invalid_webhook_signature"),
        Err(webhook::Error::Configuration) => {
            return failure(503, "forgejo_webhook_secret_unavailable");
        }
        Err(webhook::Error::Limit) => return failure(413, "webhook_too_large"),
        Err(webhook::Error::Invalid) => return failure(400, "invalid_webhook_event"),
    };
    let repository = match &event {
        Intake::Review(event) => event.repository(),
        Intake::Issue(event) => event.repository(),
        Intake::Status(event) => event.repository(),
    };
    let Some(repo) = config
        .repositories
        .iter()
        .find(|r| r.repository == repository)
    else {
        return failure(403, "repository_not_enrolled");
    };
    let _ = super::forgejo_board_sync::webhook_bridge::project_signed_webhook(&runtime.database, &repo.tenant, &repo.repository, request);
    if let Intake::Status(event) = &event {
        return super::forgejo_status_http::handle(runtime, event, repo, load());
    }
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
    let accepted = match &event {
        Intake::Status(_) => unreachable!("status intake returned above"),
        Intake::Review(_) => {
            runtime.accept_forgejo_review_event(&binding, request, secret.as_bytes(), &credential)
        }
        Intake::Issue(event) => runtime
            .accept_forgejo_issue(&binding, event, &credential)
            .map(Some),
    };
    match accepted {
        Ok(Some(created)) => reply(true, !created, if created { "queued" } else { "duplicate" }),
        Ok(None) => reply(false, false, "ignored"),
        Err(Error::Forbidden) => failure(403, "forgejo_intake_forbidden"),
        Err(Error::Conflict) => failure(409, "forgejo_enrollment_conflict"),
        Err(Error::Invalid) => failure(400, "invalid_webhook_event"),
        Err(_) => failure(503, "forgejo_intake_unavailable"),
    }
}
pub(super) fn reply(accepted: bool, duplicate: bool, reason: &str) -> Response {
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("accepted".into(), Value::Bool(accepted)),
            ("duplicate".into(), Value::Bool(duplicate)),
            ("reason".into(), Value::String(reason.into())),
        ])),
    ))
}