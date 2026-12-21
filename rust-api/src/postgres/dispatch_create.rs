//! Journaled POST dispatch with explicit queue or broker delivery.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    dispatch_operation::{self as journal, Plan, Scope, State},
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    execution::AgentTask,
    http::{Request, Response, client::LocalClient},
    ids::Uuid,
    json::{self, Object, Value},
    knative_event::{Event, Task},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::time::Duration;
pub const PATH: &str = "/v1/tasks/dispatch";
pub enum Backend {
    Queue,
    Broker { client: LocalClient, path: String },
}
impl Backend {
    fn target(&self) -> Result<Option<String>, Error> {
        match self {
            Self::Queue => Ok(None),
            Self::Broker { client, path } => {
                if !path.starts_with('/')
                    || path.starts_with("//")
                    || path.len() > 1500
                    || path.bytes().any(|b| b <= 32 || b >= 127 || b == b'#')
                {
                    return Err(Error::Invalid);
                }
                Ok(Some(format!("http://{}{path}", client.address())))
            }
        }
    }
    fn environment() -> Result<Self, Error> {
        match std::env::var("KNATIVE_DISPATCH_ENABLED")
            .unwrap_or_else(|_| "true".into())
            .to_ascii_lowercase()
            .as_str()
        {
            "false" => return Ok(Self::Queue),
            "true" => (),
            _ => return Err(Error::Invalid),
        }
        let address = std::env::var("CODETETHER_KNATIVE_GATEWAY_ADDR")
            .map_err(|_| Error::Unavailable)?
            .parse()
            .map_err(|_| Error::Invalid)?;
        let mut client =
            LocalClient::new(address, Duration::from_secs(5)).map_err(|_| Error::Invalid)?;
        if let Ok(token) = std::env::var("CODETETHER_KNATIVE_GATEWAY_TOKEN") {
            client = client.with_bearer(&token).map_err(|_| Error::Invalid)?;
        }
        let result = Self::Broker {
            client,
            path: std::env::var("CODETETHER_KNATIVE_BROKER_PATH")
                .unwrap_or_else(|_| "/a2a-server/task-broker".into()),
        };
        result.target()?;
        Ok(result)
    }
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
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    match Backend::environment() {
        Ok(b) => handle(runtime, request, identity, now, &b),
        Err(_) => failure(503, "dispatch_backend_unavailable"),
    }
}
fn authorize<A>(r: &Runtime<A>, i: &impl IdentityVerifier) -> Result<(String, String), Response> {
    super::queue_runs::authorize(
        i,
        &Services {
            database: &r.database,
            opa: &r.opa,
            roles: &r.roles,
        },
        "tasks:write",
    )
}
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
    backend: &Backend,
) -> Response {
    let (tenant, user) = match authorize(runtime, identity) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" || request.path() != PATH {
        return failure(405, "method_not_allowed");
    }
    let input = match super::dispatch_input::parse(request) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_dispatch_request"),
    };
    let key = match super::admin_instance_control::operation_id(request) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_idempotency_key"),
    };
    let target = match backend.target() {
        Ok(v) => v,
        Err(_) => return failure(503, "dispatch_backend_unavailable"),
    };
    let scope = Scope {
        tenant: &tenant,
        user: &user,
        key: &key,
    };
    let result = (|| {
        let staged = stage(runtime, identity, scope, &input, now, target.as_deref())?;
        let (response, task) = match staged {
            Staged::Cached(r) => return Ok((200, r, false)),
            Staged::Ready(r, t) => (r, t),
        };
        match backend {
            Backend::Queue => {
                let notification_failed = notify(runtime, &tenant, &task).is_err();
                let failed =
                    runtime.execution_publisher.publish(&task).is_err() || notification_failed;
                Ok((201, response, failed))
            }
            Backend::Broker { client, path } => {
                if authorize(runtime, identity).ok() != Some((tenant.clone(), user.clone())) {
                    return Err(Error::Forbidden);
                }
                let delivery = journal::claim_send(&runtime.database, scope)?;
                if Some(delivery.target.as_str()) != target.as_deref()
                    || authorize(runtime, identity).ok() != Some((tenant.clone(), user.clone()))
                {
                    let _ = journal::unknown(&runtime.database, scope);
                    return Err(Error::Forbidden);
                }
                let ack = client.post_cloudevent(path, delivery.body.as_bytes());
                let status = match ack {
                    Ok(r) if (200..300).contains(&r.status) => r.status,
                    _ => {
                        let _ = journal::unknown(&runtime.database, scope);
                        return Err(Error::OutcomeUnknown);
                    }
                };
                journal::accepted(&runtime.database, scope, status, &response)?;
                Ok((201, response, false))
            }
        }
    })();
    let mut r = match result {
        Ok((status, body, failed)) => {
            let mut r = no_store(Response::json(status, &Value::Object(body)));
            if failed {
                r.headers
                    .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
            }
            r
        }
        Err(Error::Forbidden) => failure(403, "dispatch_admission_denied"),
        Err(Error::Conflict) => failure(409, "dispatch_conflict"),
        Err(Error::OutcomeUnknown) => failure(503, "dispatch_outcome_unknown"),
        Err(_) => failure(503, "dispatch_unavailable"),
    };
    r.headers.push(("X-CodeTether-Operation-Id".into(), key));
    r
}
enum Staged {
    Cached(Object),
    Ready(Object, AgentTask),
}
fn stage<A>(
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    scope: Scope<'_>,
    input: &Object,
    now: &Timestamp,
    target: Option<&str>,
) -> Result<Staged, Error> {
    let task_id = format!(
        "task-{}",
        Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated()
    );
    let event_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let run_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let title = text(input, "title")?.ok_or(Error::Invalid)?;
    let description = text(input, "description")?.ok_or(Error::Invalid)?;
    let agent = text(input, "agent_type")?.ok_or(Error::Invalid)?;
    let model = text(input, "model")?;
    let webhook = text(input, "webhook_url")?;
    let number = |key| match input.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<u32>().map_err(|_| Error::Invalid),
        _ => Err(Error::Invalid),
    };
    let priority = number("priority")?;
    let timeout = number("task_timeout_seconds")?;
    let Some(Value::Object(metadata)) = input.get("metadata") else {
        return Err(Error::Invalid);
    };
    let mut metadata = metadata.clone();
    for (k, v) in [
        ("tenant_id", Value::String(scope.tenant.into())),
        ("user_id", Value::String(scope.user.into())),
        (
            "webhook_url",
            webhook.map_or(Value::Null, |s| Value::String(s.into())),
        ),
        ("task_timeout_seconds", Value::from(u64::from(timeout))),
    ] {
        metadata.insert(k.into(), v);
    }
    let event = Event::task_created(
        &event_id,
        &Task {
            id: &task_id,
            tenant: scope.tenant,
            user: scope.user,
            title,
            description,
            agent_type: agent,
            model,
            priority,
            timeout_seconds: timeout,
            webhook,
            metadata: &metadata,
        },
        now,
    )
    .map_err(|_| Error::Invalid)?;
    let mut c = runtime.database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(
        &mut c,
        "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
        &[Some(scope.tenant)],
    )?;
    let admitted = journal::admit(
        &mut c,
        Plan {
            scope,
            task_id: &task_id,
            intent: input,
            event: &event,
            broker_target: target,
        },
    )?;
    match admitted.state {
        State::Accepted(r) | State::Queued(r) => {
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            return Ok(Staged::Cached(r));
        }
        State::Sending | State::Unknown => return Err(Error::OutcomeUnknown),
        State::Prepared => (),
    }
    if admitted.inserted {
        one(
            &mut c,
            "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 AND NOT sessions_stopped FOR UPDATE",
            &[Some(scope.tenant)],
        )?
        .ok_or(Error::Conflict)?;
        let budget = one(
            &mut c,
            include_str!("../../sql/finops_guard.sql"),
            &[Some(scope.tenant), Some(&now.isoformat())],
        )?
        .ok_or(Error::Unavailable)?;
        if budget.get("allowed") != Some(&Value::Bool(true)) {
            return Err(Error::Forbidden);
        }
        one(
            &mut c,
            "SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            &[Some(scope.user), Some(scope.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        let quota = one(
            &mut c,
            "SELECT jsonb_build_object('allowed',allowed) FROM check_user_task_limits($1)",
            &[Some(scope.user)],
        )?
        .ok_or(Error::Unavailable)?;
        if quota.get("allowed") != Some(&Value::Bool(true)) {
            return Err(Error::Forbidden);
        }
        let date = now.isoformat();
        let metadata = json::encode(&Value::Object(metadata));
        one(&mut c,"WITH changed AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,model,priority,metadata,status,created_at,updated_at) VALUES($1,$2,NULL,$3,$4,$5,$6,$7::integer,$8::jsonb,'pending',$9::timestamptz,$9::timestamptz) RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&task_id),Some(scope.tenant),Some(title),Some(description),Some(agent),model,Some(&priority.to_string()),Some(&metadata),Some(&date)])?.ok_or(Error::Unavailable)?;
        one(&mut c,"WITH changed AS (INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,priority,notify_webhook_url,model_ref,task_timeout_seconds,created_at,updated_at) VALUES($1,$2,$3,$4,'queued',$5::integer,$6,$7,$8::integer,$9::timestamptz,$9::timestamptz) RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&run_id),Some(&task_id),Some(scope.tenant),Some(scope.user),Some(&priority.to_string()),webhook,model,Some(&timeout.to_string()),Some(&date)])?.ok_or(Error::Unavailable)?;
    }
    let task = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
        &[Some(&admitted.task_id), Some(scope.tenant)],
    )?
    .ok_or(Error::Unavailable)?;
    let response = Object::from([
        ("task_id".into(), Value::String(admitted.task_id.clone())),
        (
            "event_id".into(),
            if target.is_some() {
                Value::String(admitted.event_id)
            } else {
                Value::Null
            },
        ),
        (
            "status".into(),
            task.get("status").cloned().ok_or(Error::Unavailable)?,
        ),
        ("title".into(), Value::String(title.into())),
        ("description".into(), Value::String(description.into())),
        ("result".into(), Value::Null),
        (
            "created_at".into(),
            Value::String(
                Timestamp::from_value(task.get("created_at").ok_or(Error::Unavailable)?)
                    .map_err(|_| Error::Unavailable)?
                    .isoformat(),
            ),
        ),
        (
            "task_timeout_seconds".into(),
            Value::from(u64::from(timeout)),
        ),
        (
            "dispatched_via_knative".into(),
            Value::Bool(target.is_some()),
        ),
    ]);
    if target.is_none() {
        journal::queued(&mut c, scope, &response)?;
    }
    let task = AgentTask::from_row(&task, now).map_err(|_| Error::Unavailable)?;
    if authorize(runtime, identity).ok() != Some((scope.tenant.into(), scope.user.into())) {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Staged::Ready(response, task))
}

pub(super) fn notify<A>(runtime: &Runtime<A>, tenant: &str, task: &AgentTask) -> Result<(), Error> {
    let value = task.notification_value();
    let Value::Object(row) = &value else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(meta)) = row.get("metadata") else {
        return Err(Error::Invalid);
    };
    let required = match meta.get("required_capabilities") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(v)) => v
            .iter()
            .map(|v| match v {
                Value::String(s) => Ok(s.clone()),
                _ => Err(Error::Invalid),
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(Error::Invalid),
    };
    let profiles = super::conversations::Database::from_config(&runtime.database)
        .map_err(|_| Error::Unavailable)?;
    let scoped = crate::workers::scope_task(&value, tenant, |tenant, slug| {
        profiles.worker_profile(tenant, slug)
    })
    .map_err(|_| Error::Unavailable)?;
    let target = crate::workers::Task {
        codebase_id: None,
        target_agent: text(meta, "target_agent_name")?,
        target_worker: text(meta, "target_worker_id")?,
        agent_type: text(row, "agent_type")?,
        required_capabilities: &required,
    };
    runtime
        .workers
        .notify(&target, &scoped, |_, _, _| Err(()))
        .map_err(|_| Error::Unavailable)?;
    Ok(())
}
