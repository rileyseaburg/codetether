//! Atomic admission of a prepared immutable review chunk and its run.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_review_admission::Admitted,
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::{
    execution::AgentTask,
    forgejo::review_evidence,
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub struct Options<'a> {
    pub user: &'a str,
    pub workspace: &'a str,
    pub model: &'a str,
    pub attempt: u64,
    pub index: usize,
    /// Enabled only by an operator-configured tenant/repository/workspace scope.
    pub job_execution: bool,
}
pub fn admit(
    config: &Config,
    scope: &Scope<'_>,
    options: &Options<'_>,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object, &Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    if options.attempt == 0
        || options.attempt > i64::MAX as u64
        || options.index == 0
        || options.index > 128
        || options.model.is_empty()
        || options.model.len() > 255
        || options.model.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(options.user), Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let owner = snapshots::owner(&mut c, scope)?;
    if text(&owner, "status")? != Some("working") {
        return Err(Error::Conflict);
    }
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(options.workspace), Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&owner, &workspace)?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if meta.get("review_attempt") != Some(&options.attempt.into())
        || meta.get("review_chunks_cancelled_attempt") == Some(&options.attempt.into())
    {
        return Err(Error::Conflict);
    }
    if one(
        &mut c,
        "SELECT jsonb_build_object('attempt',attempt) FROM forgejo_review_decisions WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint",
        &[Some(scope.tenant), Some(scope.owner), Some(&options.attempt.to_string())],
    )?.is_some() {
        return Err(Error::Conflict);
    }
    let worker = text(meta, "review_safe_worker")?.ok_or(Error::Invalid)?;
    let snapshot = snapshots::stored(&mut c, scope)?.ok_or(Error::Conflict)?;
    let chunk = snapshot
        .chunks
        .get(options.index - 1)
        .ok_or(Error::Invalid)?;
    let Some(Value::Object(context)) = meta.get("review_context") else {
        return Err(Error::Invalid);
    };
    let mut fixed = context.clone();
    fixed.remove("ci");
    let mut original = snapshot.context.clone();
    original.remove("ci");
    if fixed != original {
        return Err(Error::Conflict);
    }
    let prompt = review_evidence::prompt(context, chunk, snapshot.chunks.len())
        .map_err(|_| Error::Invalid)?;
    if prompt.len() > 240000 {
        return Err(Error::Invalid);
    }
    let mut request_fields = Object::from([
        ("prompt".into(), Value::String(prompt.clone())),
        ("model".into(), Value::String(options.model.into())),
        ("workspace".into(), Value::String(options.workspace.into())),
        ("worker".into(), Value::String(worker.into())),
        ("user".into(), Value::String(options.user.into())),
    ]);
    if options.job_execution {
        request_fields.insert("job_execution".into(), Value::Bool(true));
    }
    let request = Value::Object(request_fields);
    let args = [Some(scope.tenant), Some(scope.owner)];
    let attempt = options.attempt.to_string();
    let index = options.index.to_string();
    if let Some(old) = one(
        &mut c,
        "SELECT to_jsonb(j) FROM forgejo_review_chunk_admissions j WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint AND chunk_index=$4::integer",
        &[args[0], args[1], Some(&attempt), Some(&index)],
    )? {
        if old.get("request") != Some(&request) {
            return Err(Error::Conflict);
        }
        let task = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3",
            &[
                text(&old, "task_id")?,
                Some(scope.tenant),
                Some(options.workspace),
            ],
        )?
        .ok_or(Error::Conflict)?;
        let run_id = text(&old, "run_id")?.ok_or(Error::Conflict)?.to_owned();
        one(&mut c,"SELECT jsonb_build_object('id',id) FROM task_runs WHERE id=$1 AND task_id=$2 AND tenant_id=$3",&[Some(&run_id),text(&old,"task_id")?,Some(scope.tenant)])?.ok_or(Error::Conflict)?;
        authorize(&owner, &workspace)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(Admitted {
            task: AgentTask::from_row(&task, now).map_err(|_| Error::Unavailable)?,
            run_id,
            created: false,
        });
    }
    let work_key = format!(
        "forgejo-head-review:{}:{}:{}:{}",
        scope.owner, options.attempt, options.index, chunk.sha256
    );
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM tasks WHERE tenant_id=$1 AND metadata->>'forgejo_work_key'=$2 LIMIT 1",&[Some(scope.tenant),Some(&work_key)])?.is_some(){return Err(Error::Conflict);}
    let active=one(&mut c,"SELECT jsonb_build_object('full',count(*)>=2) FROM tasks WHERE tenant_id=$1 AND metadata->>'review_owner_id'=$2 AND status IN ('pending','queued','assigned','running','working','in_progress')",&args)?.ok_or(Error::Unavailable)?;
    if active.get("full") == Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    super::knative_cleanup::check_new_work(&mut c, scope.tenant, options.workspace)?;
    let budget = one(
        &mut c,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(scope.tenant), Some(&now.isoformat())],
    )?
    .ok_or(Error::Forbidden)?;
    let quota = one(
        &mut c,
        "SELECT jsonb_build_object('allowed',allowed) FROM check_user_task_limits($1)",
        &[Some(options.user)],
    )?
    .ok_or(Error::Forbidden)?;
    if budget.get("allowed") != Some(&Value::Bool(true))
        || quota.get("allowed") != Some(&Value::Bool(true))
    {
        return Err(Error::Forbidden);
    }
    let target = if options.job_execution {
        None
    } else {
        Some(one(&mut c,"SELECT to_jsonb(w) FROM workers w WHERE tenant_id=$1 AND name=$2 AND capabilities @> '[\"review-readonly\"]'::jsonb FOR SHARE",&[Some(scope.tenant),Some(worker)])?.ok_or(Error::Forbidden)?)
    };
    let worker_id = target
        .as_ref()
        .map(|t| text(t, "worker_id")?.ok_or(Error::Forbidden))
        .transpose()?;
    let mut fields = Object::from([
        ("source".into(), Value::String("forgejo-webhook".into())),
        (
            "workflow_stage".into(),
            Value::String("review_chunk".into()),
        ),
        ("forgejo_work_key".into(), Value::String(work_key)),
        ("repo".into(), Value::String(scope.repository.into())),
        ("pr_number".into(), scope.number.into()),
        ("pr_head_sha".into(), Value::String(scope.head.into())),
        ("review_owner_id".into(), Value::String(scope.owner.into())),
        ("review_attempt".into(), options.attempt.into()),
        (
            "review_chunk_sha256".into(),
            Value::String(chunk.sha256.clone()),
        ),
        ("review_chunk_index".into(), (options.index as u64).into()),
        ("target_agent_name".into(), Value::String(worker.into())),
        (
            "required_capabilities".into(),
            Value::Array(vec![Value::String("review-readonly".into())]),
        ),
        ("max_steps".into(), 4u64.into()),
    ]);
    if let Some(worker_id) = worker_id {
        fields.insert("target_worker_id".into(), Value::String(worker_id.into()));
    }
    if options.job_execution {
        fields.insert("agent_type".into(), Value::String("plan".into()));
        fields = crate::task_jobs::route(
            &fields,
            options.workspace,
            1800,
            &std::collections::BTreeSet::from([scope.repository.to_owned()]),
        )
        .map_err(|_| Error::Invalid)?;
    }
    let target_name = text(&fields, "target_agent_name")?
        .ok_or(Error::Invalid)?
        .to_owned();
    let capabilities = json::encode(fields.get("required_capabilities").ok_or(Error::Invalid)?);
    let metadata = Value::Object(fields);
    let id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let run_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let date = now.isoformat();
    let title = format!("PR #{} review chunk {}", scope.number, options.index);
    let task=one(&mut c,"WITH t AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,model,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,'plan',$6,$7::jsonb,'pending',$8::timestamptz,$8::timestamptz) RETURNING *) SELECT to_jsonb(t) FROM t",&[Some(&id),Some(scope.tenant),Some(options.workspace),Some(&title),Some(&prompt),Some(options.model),Some(&json::encode(&metadata)),Some(&date)])?.ok_or(Error::Unavailable)?;
    c.query("INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,model_ref,task_timeout_seconds,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,$4,'queued',$5,1800,$6,$8::jsonb,$7::timestamptz,$7::timestamptz)",&[Some(&run_id),Some(&id),Some(scope.tenant),Some(options.user),Some(options.model),Some(&target_name),Some(&date),Some(&capabilities)]).map_err(|_|Error::Unavailable)?;
    c.query("INSERT INTO forgejo_review_chunk_admissions(tenant_id,owner_task_id,attempt,chunk_index,task_id,run_id,request) VALUES($1,$2,$3::bigint,$4::integer,$5,$6,$7::jsonb)",&[args[0],args[1],Some(&attempt),Some(&index),Some(&id),Some(&run_id),Some(&json::encode(&request))]).map_err(|_|Error::Unavailable)?;
    authorize(&owner, &workspace)?;
    let task = AgentTask::from_row(&task, now).map_err(|_| Error::Unavailable)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Admitted {
        task,
        run_id,
        created: true,
    })
}
