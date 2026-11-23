//! Workspace trigger endpoint, backed by durable Knative plans.
use super::{
    agent_trigger_admit::{self, Admission},
    agent_trigger_config::Config,
    agent_trigger_execute,
    agent_trigger_input::Input,
    agent_trigger_operation::{self as journal, Scope},
    conversation_runtime::Runtime,
    conversations::Database,
    execution_claim::{Error, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    conversations::access,
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    knative_event::{Event, SessionTask},
    knative_worker::{self, configmap, template},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn route(path: &str) -> Option<&str> {
    let id = path
        .strip_prefix("/v1/agent/workspaces/")?
        .strip_suffix("/trigger")?;
    (!id.is_empty() && !id.contains('/') && id.len() <= 1024).then_some(id)
}
fn id() -> Result<String, Error> {
    Uuid::generate()
        .map(|v| v.hyphenated())
        .map_err(|_| Error::Unavailable)
}
fn string<'a>(o: &'a Object, k: &str) -> Result<&'a str, Error> {
    text(o, k)?.ok_or(Error::Invalid)
}
pub(super) fn authorize<A>(
    r: &Runtime<A>,
    identity: &impl IdentityVerifier,
) -> Result<(String, String), Response> {
    super::queue_runs::authorize(
        identity,
        &Services {
            database: &r.database,
            opa: &r.opa,
            roles: &r.roles,
        },
        "tasks:write",
    )
}
pub fn from_environment<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    if let Err(r) = authorize(runtime, identity) {
        return r;
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    match std::env::var("KNATIVE_ENABLED").as_deref() {
        Ok("false") | Err(std::env::VarError::NotPresent) => {
            return super::agent_trigger_queue::handle(runtime, request, identity, now);
        }
        Ok("true") => {}
        _ => return failure(503, "invalid_trigger_backend"),
    }
    match Config::environment() {
        Ok(config) => handle(runtime, request, identity, now, &config),
        Err(_) => failure(503, "knative_trigger_not_configured"),
    }
}
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
    config: &Config,
) -> Response {
    let (tenant, user) = match authorize(runtime, identity) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let Some(workspace_id) = route(request.path()) else {
        return failure(404, "not_found");
    };
    let input = match Input::parse(request) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_trigger"),
    };
    let key = match super::admin_instance_control::operation_id(request) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_idempotency_key"),
    };
    let result = (|| {
        let database = Database::from_config(&runtime.database).map_err(|_| Error::Unavailable)?;
        let workspace = access::authorize_workspace(
            workspace_id,
            identity,
            &database,
            &runtime.opa,
            &runtime.roles,
        )
        .map_err(|_| Error::Forbidden)?;
        if workspace.tenant_id() != tenant {
            return Err(Error::Forbidden);
        }
        let requested = input.requested_session()?;
        if let Some(session) = requested {
            workspace
                .bind_session(session, &database)
                .map_err(|_| Error::Forbidden)?;
        }
        let check = || {
            matches!(authorize(runtime,identity),Ok(ref s) if s==&(tenant.clone(),user.clone()))
                && access::authorize_workspace(
                    workspace_id,
                    identity,
                    &database,
                    &runtime.opa,
                    &runtime.roles,
                )
                .is_ok_and(|w| {
                    w.tenant_id() == tenant && w.path() == workspace.path() && w.may_write()
                })
                && requested
                    .is_none_or(|session| workspace.bind_session(session, &database).is_ok())
        };
        let scope = Scope {
            tenant: &tenant,
            user: &user,
            workspace: workspace_id,
            key: &key,
        };
        let session = requested.map(str::to_owned).map(Ok).unwrap_or_else(id)?;
        let prepared = input.prepare(&runtime.routing, &workspace, &user, &session)?;
        let mut configuration = config.fingerprint(workspace_id)?;
        configuration.insert("routing".into(), prepared.routing.to_value());
        let intent = Object::from([
            ("request".into(), Value::Object(input.canonical().clone())),
            ("configuration".into(), Value::Object(configuration.clone())),
        ]);
        if let Some(record) = journal::inspect(&runtime.database, scope)? {
            if record.get("intent") != Some(&Value::Object(intent)) {
                return Err(Error::Conflict);
            }
            return agent_trigger_execute::execute(
                &runtime.database,
                scope,
                &config.kube,
                &config.broker,
                check,
            );
        }
        let task = id()?;
        let run = id()?;
        let worker_scope = knative_worker::Scope {
            namespace: &config.namespace,
            session: &session,
            tenant: &tenant,
            workspace: workspace_id,
        };
        worker_scope.service_name().map_err(|_| Error::Invalid)?;
        let snapshot = configmap::load(&config.kube, &config.namespace, &config.configmap, check)
            .map_err(|_| Error::Unavailable)?;
        let volume = config.volume(workspace_id)?;
        let pvc = match &volume {
            Value::Object(v) => Some(string(v, "name")?),
            _ => None,
        };
        let rendered = snapshot
            .render(
                &worker_scope,
                &template::Workspace {
                    mount_path: &config.mount_path,
                    base_path: &config.base_path,
                    pvc_name: pvc,
                },
            )
            .map_err(|_| Error::Invalid)?;
        let Some(Value::Object(metadata)) = prepared.arguments.get("metadata") else {
            return Err(Error::Invalid);
        };
        let model = text(metadata, "model")?
            .and_then(|v| v.split_once('/'))
            .filter(|(_, model)| !model.contains('/'))
            .map(|(provider, model)| {
                json::encode(&Value::Object(Object::from([
                    ("providerID".into(), Value::String(provider.into())),
                    ("modelID".into(), Value::String(model.into())),
                ])))
            });
        let agent = string(&prepared.arguments, "agent_type")?;
        let event = Event::session_task_created(
            &id()?,
            &config.source,
            &SessionTask {
                session: &session,
                task: &task,
                tenant: &tenant,
                prompt: input.prompt(),
                agent: Some(agent),
                model: model.as_deref(),
                metadata,
                notify_email: input.email()?,
            },
            now,
        )
        .map_err(|_| Error::Invalid)?;
        let response = Object::from([
            ("success".into(), Value::Bool(true)),
            ("task_id".into(), Value::String(task.clone())),
            ("session_id".into(), Value::String(session.clone())),
            (
                "message".into(),
                Value::String(format!("Task queued for Knative worker (task: {task})")),
            ),
            ("workspace_id".into(), Value::String(workspace_id.into())),
            ("agent".into(), Value::String(agent.into())),
            ("knative".into(), Value::Bool(true)),
            ("routing".into(), prepared.routing.to_value()),
        ]);
        let plan = Object::from([
            ("namespace".into(), Value::String(config.namespace.clone())),
            (
                "kube_address".into(),
                Value::String(config.kube.address().to_string()),
            ),
            (
                "broker_address".into(),
                Value::String(config.broker.address().to_string()),
            ),
            (
                "broker_path".into(),
                Value::String(config.broker_path.clone()),
            ),
            ("service".into(), rendered.service),
            ("trigger".into(), rendered.trigger),
            ("volume".into(), volume),
            ("event_body".into(), Value::String(event.body().into())),
            ("response".into(), Value::Object(response)),
            ("configmap_uid".into(), Value::String(snapshot.uid)),
            (
                "configmap_version".into(),
                Value::String(snapshot.resource_version),
            ),
        ]);
        agent_trigger_execute::validate_admission(&plan, scope, &task, &session)?;
        agent_trigger_admit::admit(
            &runtime.database,
            Admission {
                scope,
                workspace: &workspace,
                task: &task,
                session: &session,
                run: &run,
                input: &input,
                routing: &runtime.routing,
                configuration: &configuration,
                plan: &plan,
                now,
            },
            check,
        )?;
        agent_trigger_execute::execute(
            &runtime.database,
            scope,
            &config.kube,
            &config.broker,
            check,
        )
    })();
    let mut response = match result {
        Ok(v) => no_store(Response::json(200, &Value::Object(v))),
        Err(Error::Invalid) => failure(422, "invalid_trigger_configuration"),
        Err(Error::Forbidden) => failure(403, "trigger_forbidden"),
        Err(Error::Conflict) => failure(409, "trigger_conflict"),
        Err(Error::OutcomeUnknown) => failure(503, "trigger_outcome_unknown"),
        Err(_) => failure(503, "trigger_unavailable"),
    };
    response
        .headers
        .push(("X-CodeTether-Operation-Id".into(), key));
    response
}
