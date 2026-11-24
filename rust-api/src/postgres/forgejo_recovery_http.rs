//! Explicit legacy recovery uses current issue enrollment and caller authority.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{failure, no_store},
    forgejo_issue_inbox::Binding,
    forgejo_legacy_admission::{self, Outcome},
    forgejo_legacy_recovery::{self, Assessment, Source, Verification},
};
use crate::{
    forgejo::{
        config::{self, Config},
        legacy_recovery::Client,
    },
    github::mention::Mentions,
    http::{Request, Response},
    json::{self, Object, Value},
};
pub const PATH: &str = "/v1/agent/forgejo/legacy-recovery";

pub fn from_env<A: Authenticate>(runtime: &Runtime<A>, request: &Request) -> Response {
    handle(runtime, request, Config::from_environment)
}
/// Configuration is operator-owned; the request supplies only a delivery key and mode.
pub fn handle<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    load: impl FnOnce() -> Result<Option<Config>, String>,
) -> Response {
    if request.method != "POST" {
        return failure(405, "method_not_allowed");
    }
    if request.target != PATH || request.body.len() > 4096 {
        return failure(400, "invalid_recovery_request");
    }
    let Ok(Value::Object(mut fields)) = std::str::from_utf8(&request.body)
        .map_err(|_| ())
        .and_then(|s| json::parse(s).map_err(|_| ()))
    else {
        return failure(400, "invalid_recovery_request");
    };
    let Some(Value::String(key)) = fields.remove("delivery_key") else {
        return failure(400, "invalid_recovery_key");
    };
    let enqueue = match fields.remove("enqueue") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        _ => return failure(400, "invalid_recovery_mode"),
    };
    if !fields.is_empty() || key.is_empty() || key.len() > 2048 || key.chars().any(char::is_control)
    {
        return failure(400, "invalid_recovery_request");
    }
    let Some((repository, _)) = key.split_once('#') else {
        return failure(400, "invalid_recovery_key");
    };
    let Ok(Some(config)) = load() else {
        return failure(503, "recovery_configuration_unavailable");
    };
    let mut matches = config.issues.iter().filter(|r| r.repository == repository);
    let Some(repo) = matches.next() else {
        return failure(403, "recovery_repository_not_enrolled");
    };
    if matches.next().is_some() {
        return failure(503, "ambiguous_recovery_enrollment");
    }
    let binding = Binding {
        tenant: &repo.tenant,
        repository: &repo.repository,
        workspace: &repo.workspace,
        worker: &repo.worker,
        model: &repo.model,
    };
    let subject = match runtime.issue_subject(&binding, request) {
        Ok(v) => v,
        Err(e) => return error(e),
    };
    let Ok(token) = config::read(&config.forgejo_token, 4096) else {
        return failure(503, "recovery_credentials_unavailable");
    };
    let Ok(client) = Client::new(config.address, repository, token.trim()) else {
        return failure(503, "recovery_credentials_unavailable");
    };
    let bot = std::env::var("FORGEJO_BOT_USERNAME").unwrap_or_else(|_| "codetether".into());
    let aliases = std::env::var("CODETETHER_BOT_ALIASES").unwrap_or_default();
    let mentions = Mentions::new(&bot, &aliases);
    let source = Source {
        client: &client,
        mentions: &mentions,
        bot: &bot,
    };
    let authorize =
        |row: &Object| runtime.authorize_issue_workspace(&binding, request, &subject, row);
    if enqueue {
        match forgejo_legacy_admission::recover(
            &runtime.database,
            &binding,
            &key,
            &source,
            authorize,
        ) {
            Ok(Outcome::Queued { delivery_key }) => reply(true, true, "queued", &delivery_key),
            Ok(Outcome::Local(value)) => local(value, &key),
            Ok(Outcome::ProviderRejected(reason)) => reply(false, false, reason, &key),
            Err(e) => error(e),
        }
    } else {
        match forgejo_legacy_recovery::verify(&runtime.database, &binding, &key, &source, authorize)
        {
            Ok(Verification::Eligible { .. }) => reply(true, false, "eligible", &key),
            Ok(Verification::Local(value)) => local(value, &key),
            Ok(Verification::ProviderRejected(reason)) => reply(false, false, reason, &key),
            Err(e) => error(e),
        }
    }
}
fn local(value: Assessment, key: &str) -> Response {
    match value {
        Assessment::Missing => reply(false, false, "legacy-delivery-not-found", key),
        Assessment::Blocked(reason) => reply(false, false, reason, key),
        Assessment::Candidate(_) => failure(503, "incomplete_recovery_verification"),
    }
}
fn reply(eligible: bool, queued: bool, reason: &str, key: &str) -> Response {
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("eligible".into(), Value::Bool(eligible)),
            ("queued".into(), Value::Bool(queued)),
            ("reason".into(), Value::String(reason.into())),
            ("delivery_key".into(), Value::String(key.into())),
        ])),
    ))
}
fn error(error: Error) -> Response {
    failure(
        match error {
            Error::Invalid => 400,
            Error::Forbidden => 403,
            Error::Conflict => 409,
            _ => 503,
        },
        match error {
            Error::Invalid => "invalid_recovery",
            Error::Forbidden => "recovery_forbidden",
            Error::Conflict => "recovery_conflict",
            Error::OutcomeUnknown => "recovery_commit_unknown",
            Error::Unavailable => "recovery_unavailable",
        },
    )
}
