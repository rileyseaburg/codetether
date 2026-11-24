//! Typed user task submission through server routing and workspace authorization.
use super::{
    conversations::Database,
    execution_claim::Error,
    execution_create,
    execution_rest::{access_failure, failure, no_store},
    usage,
};
use crate::{
    conversations::{access, resume_notify},
    dispatch::Prepared,
    execution::store::Publisher,
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
    protocol::rpc::tasks::AccessError,
    routing,
    timestamp::Timestamp,
};
#[cfg(test)]
#[path = "external_metadata_tests.rs"]
mod external_metadata_tests;
pub struct Services<'a, P> {
    pub database: &'a usage::Config,
    pub opa: &'a Opa,
    pub roles: &'a RoleConfig,
    pub routing: &'a routing::Config,
    pub publisher: P,
    pub workers: &'a crate::workers::ConnectedRegistry,
}
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
fn text<'a>(body: &'a Object, key: &str) -> Result<Option<&'a str>, ()> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.is_empty() && !value.contains('\0') => Ok(Some(value)),
        _ => Err(()),
    }
}
pub(super) fn prepare(
    body: &Object,
    user: &Object,
    config: &routing::Config,
) -> Result<(String, Prepared), ()> {
    if body.keys().any(|key| {
        ![
            "workspace_id",
            "title",
            "prompt",
            "agent_type",
            "priority",
            "model",
            "model_ref",
            "target_agent_name",
            "worker_personality",
            "deadline_seconds",
            "notify_email",
            "git_url",
            "git_branch",
        ]
        .contains(&key.as_str())
    }) {
        return Err(());
    }
    let workspace = text(body, "workspace_id")?.ok_or(())?;
    let title = text(body, "title")?.ok_or(())?;
    let prompt = text(body, "prompt")?.ok_or(())?;
    let agent = text(body, "agent_type")?.unwrap_or("build");
    if workspace.len() > 1024
        || title.len() > 1024
        || prompt.len() > 512 * 1024
        || agent.len() > 256
    {
        return Err(());
    }
    let priority = match body.get("priority") {
        None => 0_i32,
        Some(Value::Number(number)) => number.as_str().parse::<i32>().map_err(|_| ())?,
        _ => return Err(()),
    };
    let mut metadata = Object::new();
    if let Some(value) = body.get("deadline_seconds") {
        let candidate = Object::from([("deadline_seconds".into(), value.clone())]);
        super::execution_create::deadline_seconds(&candidate).map_err(|_| ())?;
        metadata.insert("deadline_seconds".into(), value.clone());
    }
    if let Some(value) = body.get("notify_email") {
        let candidate = Object::from([("notify_email".into(), value.clone())]);
        super::execution_create::notification_email(&candidate).map_err(|_| ())?;
        metadata.insert("notify_email".into(), value.clone());
    }
    super::execution_clone::enrich(body, agent, workspace, &mut metadata)?;
    for key in ["tenant_id", "user_id"] {
        if let Some(value) = user.get(key) {
            metadata.insert(key.into(), value.clone());
        }
    }
    let (routing, metadata) = config
        .select(routing::Request {
            prompt,
            agent_type: agent,
            file_count: 0,
            metadata: &metadata,
            model: text(body, "model")?,
            model_ref: text(body, "model_ref")?,
            target_agent: text(body, "target_agent_name")?,
            personality: text(body, "worker_personality")?,
        })
        .map_err(|_| ())?;
    let arguments = Object::from([
        ("codebase_id".into(), Value::String(workspace.into())),
        ("title".into(), Value::String(title.into())),
        ("prompt".into(), Value::String(prompt.into())),
        ("agent_type".into(), Value::String(agent.into())),
        ("priority".into(), Value::from(i64::from(priority))),
        ("metadata".into(), Value::Object(metadata)),
    ]);
    Ok((workspace.into(), Prepared { arguments, routing }))
}
pub fn handle<P: Publisher>(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_, P>,
    now: &Timestamp,
) -> Response {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return access_failure(error),
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return failure(403, "tenant_required");
    };
    if tenant.is_empty() {
        return failure(403, "tenant_required");
    }
    let input = match build_input(
        &user,
        "tasks:write",
        &Object::from([("tenant_id".into(), Value::String(tenant.clone()))]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return failure(401, "invalid_identity"),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "policy_unavailable"),
    }
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    if request.body.len() > 1024 * 1024 {
        return failure(413, "submission_too_large");
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() > 1
        || types.first().is_some_and(|raw| {
            std::str::from_utf8(raw).map_or(true, |value| {
                !value
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
        })
    {
        return failure(415, "unsupported_media_type");
    }
    if request.target.contains('?') {
        return failure(422, "invalid_submission_query");
    }
    let Some(Value::Object(body)) = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|raw| json::parse(raw).ok())
    else {
        return failure(422, "invalid_submission");
    };
    let legacy = request.path() == "/mcp/v1/tasks";
    let mut body = if legacy {
        match super::mcp_task_create::normalize(&body) {
            Ok(body) => body,
            Err(()) => return failure(422, "invalid_submission"),
        }
    } else {
        body
    };
    let scoped = match super::execution_rest::route(request.path()) {
        Some(super::execution_rest::Route::WorkspaceList(id)) => Some(id),
        _ => None,
    };
    if let Some(id) = &scoped {
        match body.get("workspace_id") {
            None | Some(Value::Null) => (),
            Some(Value::String(value)) if value == id => (),
            _ => return failure(422, "workspace_does_not_match_path"),
        }
        body.insert("workspace_id".into(), Value::String(id.clone()));
    }
    let (workspace, prepared) = match prepare(&body, &user, services.routing) {
        Ok(value) => value,
        Err(()) => return failure(422, "invalid_submission"),
    };
    let config = services.database;
    let database = match Database::from_config(config) {
        Ok(database) => database,
        Err(_) => return failure(503, "workspace_unavailable"),
    };
    let verified = Verified(user);
    let workspace = match access::authorize_workspace(
        &workspace,
        &verified,
        &database,
        services.opa,
        services.roles,
    ) {
        Ok(workspace) => workspace,
        Err(error) => {
            return failure(
                match error {
                    access::Error::Unauthenticated => 401,
                    access::Error::Forbidden => 403,
                    access::Error::NotFound => 404,
                    access::Error::Unavailable => 503,
                },
                "workspace_unavailable",
            );
        }
    };
    let id = match Uuid::generate() {
        Ok(id) => id.hyphenated(),
        Err(_) => return failure(503, "id_unavailable"),
    };
    let profiles = |tenant: &str, slug: &str| database.worker_profile(tenant, slug);
    let owns = |tenant: &str, worker: &str, workspace: &str| {
        database
            .worker_owns(tenant, worker, workspace)
            .map_err(|_| ())
    };
    let notifier = resume_notify::Notifier {
        registry: services.workers,
        profiles: &profiles,
        owns: &owns,
    };
    let notified = std::cell::Cell::new(0usize);
    let notification_failed = std::cell::Cell::new(false);
    let publish = |task: &crate::execution::AgentTask| {
        match notifier.publish_task(&workspace, task) {
            Ok(workers) => notified.set(workers.len()),
            Err(_) => notification_failed.set(true),
        }
        services.publisher.publish(task)
    };
    match execution_create::create(config, &workspace, &prepared, &id, now, &publish) {
        Ok(created) => {
            let mut response = no_store(Response::json(
                201,
                &if legacy {
                    super::mcp_task_create::project(&created.task)
                } else if scoped.is_some() {
                    Value::Object(Object::from([
                        ("success".into(), Value::Bool(true)),
                        ("task".into(), created.task.to_value()),
                    ]))
                } else {
                    created.task.to_value()
                },
            ));
            response
                .headers
                .push(("Location".into(), format!("/v1/agent/tasks/{id}")));
            if notification_failed.get() {
                response
                    .headers
                    .push(("X-CodeTether-Notification-Errors".into(), "1".into()));
            } else {
                response.headers.push((
                    "X-CodeTether-Workers-Notified".into(),
                    notified.get().to_string(),
                ));
            }
            if created.publication.is_err() {
                response
                    .headers
                    .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
            }
            response
        }
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("creation_outcome_unknown".into()),
                ),
                ("task_id".into(), Value::String(id)),
            ])),
        )),
        Err(Error::Invalid) => failure(422, "invalid_submission"),
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::Conflict) => failure(409, "task_id_conflict"),
        Err(Error::Unavailable) => failure(503, "creation_unavailable"),
    }
}
