//! Tenant/user-scoped durable idempotency and atomic task/queue admission.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    conversations::access::WorkspaceBinding,
    execution::AgentTask,
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    let services = Services {
        database: &runtime.database,
        opa: &runtime.opa,
        roles: &runtime.roles,
    };
    let (tenant, user) = match super::queue_runs::authorize(identity, &services, "tasks:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" || request.path() != super::automation_read::PATH {
        return failure(405, "method_not_allowed");
    }
    let input = match super::automation_input::parse(request) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_automation_task"),
    };
    let key = match super::admin_instance_control::operation_id(request) {
        Ok(k) => k,
        Err(_) => return failure(422, "invalid_idempotency_key"),
    };
    let workspace = match text(&input, "codebase_id") {
        Ok(Some("global")) => None,
        Ok(Some(id)) => match runtime.authorize_rule_workspace(identity, id) {
            Ok(w) if w.tenant_id() == tenant && w.may_write() => Some(w),
            Ok(_) | Err(Error::Forbidden) => return failure(403, "workspace_forbidden"),
            Err(_) => return failure(503, "workspace_unavailable"),
        },
        _ => return failure(422, "invalid_workspace"),
    };
    super::automation_read::limited(&tenant, &user, || {
        let result = create(
            runtime,
            identity,
            Admission {
                tenant: &tenant,
                user: &user,
                key: &key,
                input: &input,
                workspace: workspace.as_ref(),
                now,
            },
        );
        let mut response = match result {
            Ok((response, Some(task))) => {
                let notification_failed = workspace.is_none()
                    && super::dispatch_create::notify(runtime, &tenant, &task).is_err();
                let failed =
                    runtime.execution_publisher.publish(&task).is_err() || notification_failed;
                let mut r = no_store(Response::json(201, &Value::Object(response)));
                if failed {
                    r.headers
                        .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
                }
                r
            }
            Ok((mut response, None)) => {
                response.insert("_idempotent_replay".into(), Value::String("true".into()));
                no_store(Response::json(200, &Value::Object(response)))
            }
            Err(Error::Conflict) => failure(409, "idempotency_conflict"),
            Err(Error::Forbidden) => failure(403, "task_admission_denied"),
            Err(Error::OutcomeUnknown) => failure(503, "creation_outcome_unknown"),
            Err(_) => failure(503, "automation_unavailable"),
        };
        response
            .headers
            .push(("X-CodeTether-Operation-Id".into(), key.clone()));
        response
    })
}
struct Admission<'a> {
    tenant: &'a str,
    user: &'a str,
    key: &'a str,
    input: &'a Object,
    workspace: Option<&'a WorkspaceBinding>,
    now: &'a Timestamp,
}
fn create<A>(
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    a: Admission<'_>,
) -> Result<(Object, Option<AgentTask>), Error> {
    let Admission {
        tenant,
        user,
        key,
        input,
        workspace,
        now,
    } = a;
    let task_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let run_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let payload = json::encode(&Value::Object(input.clone()));
    let mut c = runtime.database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(
        &mut c,
        "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
        &[Some(tenant)],
    )?;
    let inserted=c.query("INSERT INTO automation_creation_operations(tenant_id,user_id,operation_key,request,task_id,run_id) VALUES($1,$2,$3,$4::jsonb,$5,$6) ON CONFLICT(tenant_id,user_id,operation_key) DO NOTHING",&[Some(tenant),Some(user),Some(key),Some(&payload),Some(&task_id),Some(&run_id)]).map_err(|_|Error::Unavailable)?;
    if inserted.transaction != Transaction::InTransaction
        || !matches!(inserted.command.as_str(), "INSERT 0 0" | "INSERT 0 1")
    {
        return Err(Error::Unavailable);
    }
    let operation=one(&mut c,"SELECT to_jsonb(o) FROM automation_creation_operations o WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 FOR UPDATE",&[Some(tenant),Some(user),Some(key)])?.ok_or(Error::Unavailable)?;
    if operation.get("request") != Some(&Value::Object(input.clone())) {
        return Err(Error::Conflict);
    }
    if let Some(Value::Object(response)) = operation.get("response") {
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok((response.clone(), None));
    }
    if inserted.command != "INSERT 0 1" {
        return Err(Error::Unavailable);
    }
    // Tenant and user locks serialize admission with budget/profile changes.
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let budget = one(
        &mut c,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(tenant), Some(&now.isoformat())],
    )?
    .ok_or(Error::Unavailable)?;
    if budget.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    let account=one(&mut c,"SELECT jsonb_build_object('email',email) FROM users WHERE id=$1 AND tenant_id=$2 FOR UPDATE",&[Some(user),Some(tenant)])?.ok_or(Error::Forbidden)?;
    let quota = one(
        &mut c,
        "SELECT jsonb_build_object('allowed',allowed) FROM check_user_task_limits($1)",
        &[Some(user)],
    )?
    .ok_or(Error::Unavailable)?;
    if quota.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    if let Some(w) = workspace {
        one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",&[Some(w.id()),Some(tenant),Some(w.path())])?.ok_or(Error::Forbidden)?;
    }
    let email = text(input, "notify_email")?.or(text(&account, "email")?);
    if email.is_some_and(|s| crate::notifications::email::address(s).is_err()) {
        return Err(Error::Invalid);
    }
    let title = text(input, "title")?.ok_or(Error::Invalid)?;
    let description = text(input, "description")?.ok_or(Error::Invalid)?;
    let agent = text(input, "agent_type")?.ok_or(Error::Invalid)?;
    let model = text(input, "model")?.ok_or(Error::Invalid)?;
    let priority = json::encode(input.get("priority").ok_or(Error::Invalid)?);
    let metadata = json::encode(&Value::Object(Object::from([
        ("model".into(), Value::String(model.into())),
        ("source".into(), Value::String("automation".into())),
    ])));
    let date = now.isoformat();
    let task=one(&mut c,"WITH changed AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,model,priority,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8::integer,$9::jsonb,'pending',$10::timestamptz,$10::timestamptz) RETURNING *) SELECT to_jsonb(changed) FROM changed",&[Some(&task_id),Some(tenant),workspace.map(WorkspaceBinding::id),Some(title),Some(description),Some(agent),Some(model),Some(&priority),Some(&metadata),Some(&date)])?.ok_or(Error::Unavailable)?;
    one(&mut c,"WITH changed AS (INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,priority,notify_email,notify_webhook_url,created_at,updated_at) VALUES($1,$2,$3,$4,'queued',$5::integer,$6,$7,$8::timestamptz,$8::timestamptz) RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&run_id),Some(&task_id),Some(tenant),Some(user),Some(&priority),email,text(input,"webhook_url")?,Some(&date)])?.ok_or(Error::Unavailable)?;
    let task = AgentTask::from_row(&task, now).map_err(|_| Error::Unavailable)?;
    let response = Object::from([
        ("task_id".into(), Value::String(task_id)),
        ("run_id".into(), Value::String(run_id)),
        ("status".into(), Value::String("queued".into())),
        ("title".into(), Value::String(title.into())),
        ("description".into(), Value::String(description.into())),
        ("model".into(), Value::String(model.into())),
        ("created_at".into(), Value::String(date)),
    ]);
    let encoded = json::encode(&Value::Object(response.clone()));
    let updated=c.query("UPDATE automation_creation_operations SET response=$4::jsonb WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3",&[Some(tenant),Some(user),Some(key),Some(&encoded)]).map_err(|_|Error::Unavailable)?;
    if updated.command != "UPDATE 1" || updated.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    let services = Services {
        database: &runtime.database,
        opa: &runtime.opa,
        roles: &runtime.roles,
    };
    match super::queue_runs::authorize(identity, &services, "tasks:write") {
        Ok(scope) if scope == (tenant.into(), user.into()) => (),
        _ => return Err(Error::Forbidden),
    }
    if let Some(w) = workspace {
        let current = runtime.authorize_rule_workspace(identity, w.id())?;
        if !current.may_write() || current.tenant_id() != tenant || current.path() != w.path() {
            return Err(Error::Forbidden);
        }
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok((response, Some(task)))
}
