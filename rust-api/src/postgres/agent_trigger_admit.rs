//! Atomic journal, task, and run admission for Knative workspace triggers.
use super::{
    Transaction,
    agent_trigger_input::Input,
    agent_trigger_operation::{self as journal, Plan, Scope},
    execution_claim::{Error, command, one, text},
    execution_create,
    usage::Config,
};
use crate::{
    conversations::access::WorkspaceBinding,
    json::{Object, Value},
    routing,
    timestamp::Timestamp,
};
pub struct Admission<'a> {
    pub scope: Scope<'a>,
    pub workspace: &'a WorkspaceBinding,
    pub task: &'a str,
    pub session: &'a str,
    pub run: &'a str,
    pub input: &'a Input,
    pub routing: &'a routing::Config,
    pub configuration: &'a Object,
    pub plan: &'a Object,
    pub now: &'a Timestamp,
}
/// Caller must validate the plan against these identifiers and authorize scope.
/// The callback rechecks identity, policy, and unchanged workspace binding.
pub fn admit(
    config: &Config,
    a: Admission<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<journal::Admission, Error> {
    admit_inner(config, a, &mut authorize, None)
}
/// Queue completion and its response commit atomically with the task/run.
pub(super) fn admit_queue(
    config: &Config,
    a: Admission<'_>,
    mut authorize: impl FnMut() -> bool,
    response: &Object,
) -> Result<journal::Admission, Error> {
    if text(response, "task_id")? != Some(a.task)
        || text(response, "session_id")? != Some(a.session)
    {
        return Err(Error::Invalid);
    }
    admit_inner(config, a, &mut authorize, Some(response))
}
fn admit_inner(
    config: &Config,
    a: Admission<'_>,
    authorize: &mut impl FnMut() -> bool,
    response: Option<&Object>,
) -> Result<journal::Admission, Error> {
    if !authorize()
        || a.workspace.id() != a.scope.workspace
        || a.workspace.tenant_id() != a.scope.tenant
        || !a.workspace.may_write()
    {
        return Err(Error::Forbidden);
    }
    let mut prepared = a
        .input
        .prepare(a.routing, a.workspace, a.scope.user, a.session)?;
    if response.is_some() {
        let Some(Value::Object(mut metadata)) = prepared.arguments.get("metadata").cloned() else {
            return Err(Error::Invalid);
        };
        metadata.insert("knative".into(), Value::Bool(false));
        prepared
            .arguments
            .insert("metadata".into(), Value::Object(metadata));
    }
    let intent = Object::from([
        ("request".into(), Value::Object(a.input.canonical().clone())),
        (
            "configuration".into(),
            Value::Object(a.configuration.clone()),
        ),
    ]);
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(
        &mut c,
        "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
        &[Some(a.scope.tenant)],
    )?;
    let mut admitted = journal::admit(
        &mut c,
        Plan {
            scope: a.scope,
            task: a.task,
            session: a.session,
            intent: &intent,
            plan: a.plan,
        },
    )?;
    if !admitted.inserted {
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        return Ok(admitted);
    }
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 AND NOT sessions_stopped FOR UPDATE",
        &[Some(a.scope.tenant)],
    )?
    .ok_or(Error::Conflict)?;
    let budget = one(
        &mut c,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(a.scope.tenant), Some(&a.now.isoformat())],
    )?
    .ok_or(Error::Unavailable)?;
    if budget.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(a.scope.user), Some(a.scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let quota = one(
        &mut c,
        "SELECT jsonb_build_object('allowed',allowed) FROM check_user_task_limits($1)",
        &[Some(a.scope.user)],
    )?
    .ok_or(Error::Unavailable)?;
    if quota.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    c.query("INSERT INTO sessions(id,workspace_id,tenant_id) VALUES($1,$2,$3) ON CONFLICT(id) DO NOTHING",&[Some(a.session),Some(a.scope.workspace),Some(a.scope.tenant)]).map_err(|_|Error::Unavailable)?;
    one(&mut c,"SELECT jsonb_build_object('id',id) FROM sessions WHERE id=$1 AND workspace_id=$2 AND (tenant_id=$3 OR tenant_id IS NULL) FOR SHARE",&[Some(a.session),Some(a.scope.workspace),Some(a.scope.tenant)])?.ok_or(Error::Forbidden)?;
    execution_create::create_in_transaction(&mut c, a.workspace, &prepared, a.task, a.now)?;
    let updated=c.query("UPDATE workspaces SET session_id=$3,updated_at=$4::timestamptz WHERE id=$1 AND tenant_id=$2",&[Some(a.scope.workspace),Some(a.scope.tenant),Some(a.session),Some(&a.now.isoformat())]).map_err(|_|Error::Unavailable)?;
    if updated.command != "UPDATE 1" {
        return Err(Error::Forbidden);
    }

    let model = match prepared.arguments.get("metadata") {
        Some(Value::Object(m)) => text(m, "model")?,
        _ => None,
    };
    let result = c
        .query(
            "UPDATE tasks SET model=$2 WHERE id=$1",
            &[Some(a.task), model],
        )
        .map_err(|_| Error::Unavailable)?;
    if result.command != "UPDATE 1" {
        return Err(Error::Unavailable);
    }
    one(&mut c,"WITH created AS (INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,notify_email,model_ref,created_at,updated_at) VALUES($1,$2,$3,$4,'queued',$5,$6,$7::timestamptz,$7::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(a.run),Some(a.task),Some(a.scope.tenant),Some(a.scope.user),a.input.email()?,prepared.routing.model_ref.as_deref(),Some(&a.now.isoformat())])?.ok_or(Error::Unavailable)?;
    if let Some(response) = response {
        let encoded = crate::json::encode(&Value::Object(response.clone()));
        admitted.record=one(&mut c,"WITH done AS (UPDATE agent_trigger_operations SET status='completed',phase='queued',result=$5::jsonb,updated_at=NOW() WHERE tenant_id=$1 AND user_id=$2 AND workspace_id=$3 AND operation_key=$4 AND phase='admitted' AND status='running' RETURNING *) SELECT to_jsonb(done) FROM done",&[Some(a.scope.tenant),Some(a.scope.user),Some(a.scope.workspace),Some(a.scope.key),Some(&encoded)])?.ok_or(Error::Conflict)?;
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(admitted)
}
