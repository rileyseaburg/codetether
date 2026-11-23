//! Atomic review task + run admission. Network PR reads happen before entry;
//! publication/wakeup must happen only after a confirmed commit.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    execution::AgentTask,
    forgejo::{fix_handoff, pull_request::PullRequest, review_handoff},
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub struct Scope<'a> {
    pub tenant: &'a str,
    pub user: &'a str,
    pub parent: &'a str,
    pub repository: &'a str,
}
pub struct Options<'a> {
    pub model: &'a str,
    pub priority: u32,
    pub timeout: u32,
    /// Operator-configured Job workspaces for this tenant and repository.
    pub job_workspaces: &'a [String],
}
pub struct Admitted {
    pub task: AgentTask,
    pub run_id: String,
    pub created: bool,
}
pub fn admit(
    config: &Config,
    scope: &Scope<'_>,
    pr: &PullRequest,
    options: &Options<'_>,
    now: &Timestamp,
    authorize: impl FnMut(&Object, &Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    admit_stage(config, scope, pr, options, now, false, authorize)
}
pub fn admit_fix(
    config: &Config,
    scope: &Scope<'_>,
    pr: &PullRequest,
    options: &Options<'_>,
    now: &Timestamp,
    authorize: impl FnMut(&Object, &Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    admit_stage(config, scope, pr, options, now, true, authorize)
}
fn admit_stage(
    config: &Config,
    scope: &Scope<'_>,
    pr: &PullRequest,
    options: &Options<'_>,
    now: &Timestamp,
    fix: bool,
    mut authorize: impl FnMut(&Object, &Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    if options.model.is_empty()
        || options.model.len() > 255
        || options.model.chars().any(char::is_control)
        || options.priority > 100
        || !(1..=604800).contains(&options.timeout)
    {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    // Tenant admission lock serializes budget decisions and duplicate checks.
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(scope.user), Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let parent = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(scope.parent), Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let prepared = if fix {
        // A replay reconstructs the original attempt instead of allocating a
        // new one. Both the journal and legacy task history are tenant-scoped.
        let old = one(
            &mut c,
            "SELECT to_jsonb(j) FROM forgejo_review_admissions j WHERE tenant_id=$1 AND parent_task_id=$2 AND request->'metadata'->>'workflow_stage'='fix'",
            &[Some(scope.tenant), Some(scope.parent)],
        )?;
        let history = if let Some(old) = old {
            let Some(Value::Object(request)) = old.get("request") else {
                return Err(Error::Conflict);
            };
            let Some(Value::Object(metadata)) = request.get("metadata") else {
                return Err(Error::Conflict);
            };
            let Some(Value::Number(attempt)) = metadata.get("fix_attempt") else {
                return Err(Error::Conflict);
            };
            let attempt = attempt
                .as_str()
                .parse::<u64>()
                .map_err(|_| Error::Conflict)?;
            if !(1..=fix_handoff::MAX_ATTEMPTS).contains(&attempt) {
                return Err(Error::Conflict);
            }
            fix_handoff::History {
                attempts: attempt - 1,
                active: false,
                review_already_handled: false,
            }
        } else {
            let row = one(&mut c,
                "SELECT jsonb_build_object('attempts',count(*)::text,'active',COALESCE(bool_or(status IN ('pending','queued','assigned','running','working')),false),'handled',COALESCE(bool_or(metadata->>'review_task_id'=$5),false)) FROM tasks WHERE tenant_id=$1 AND metadata->>'source'='forgejo-webhook' AND metadata->>'workflow_stage'='fix' AND metadata->>'repo'=$2 AND metadata->>'pr_number'=$3 AND lower(metadata->>'pr_head_sha')=lower($4)",
                &[Some(scope.tenant),Some(scope.repository),Some(&pr.number.to_string()),Some(&pr.head_sha),Some(scope.parent)])?.ok_or(Error::Unavailable)?;
            fix_handoff::History {
                attempts: text(&row, "attempts")?
                    .ok_or(Error::Unavailable)?
                    .parse()
                    .map_err(|_| Error::Unavailable)?,
                active: row.get("active") == Some(&Value::Bool(true)),
                review_already_handled: row.get("handled") == Some(&Value::Bool(true)),
            }
        };
        fix_handoff::prepare(&parent, scope.repository, pr, &history)
    } else {
        review_handoff::prepare(&parent, scope.repository, pr)
    };
    let mut draft = prepared.map_err(|e| match e {
        review_handoff::Error::Invalid => Error::Invalid,
        review_handoff::Error::NotReady => Error::Conflict,
    })?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(&draft.workspace), Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&parent, &workspace)?;
    let job_routed = options.job_workspaces.contains(&draft.workspace);
    let timeout = if job_routed {
        options.timeout.min(7200)
    } else {
        options.timeout
    };
    if job_routed {
        draft.metadata = crate::task_jobs::route(
            &draft.metadata,
            &draft.workspace,
            u64::from(timeout),
            &std::collections::BTreeSet::from([scope.repository.to_owned()]),
        )
        .map_err(|_| Error::Invalid)?;
    }
    let request = Value::Object(Object::from([
        ("metadata".into(), Value::Object(draft.metadata.clone())),
        ("model".into(), Value::String(options.model.into())),
        ("priority".into(), (options.priority as u64).into()),
        ("timeout".into(), (timeout as u64).into()),
        ("user".into(), Value::String(scope.user.into())),
    ]));
    let request = if fix {
        let Value::Object(mut fields) = request else {
            unreachable!()
        };
        fields.insert("prompt".into(), Value::String(draft.prompt.clone()));
        Value::Object(fields)
    } else {
        request
    };
    if let Some(old) = one(
        &mut c,
        "SELECT to_jsonb(j) FROM forgejo_review_admissions j WHERE tenant_id=$1 AND work_key=$2",
        &[Some(scope.tenant), Some(&draft.work_key)],
    )? {
        if old.get("request") != Some(&request) {
            return Err(Error::Conflict);
        }
        let task = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
            &[text(&old, "task_id")?, Some(scope.tenant)],
        )?
        .ok_or(Error::Conflict)?;
        if text(&task, "workspace_id")? != Some(draft.workspace.as_str()) {
            return Err(Error::Conflict);
        }
        let run_id = text(&old, "run_id")?.ok_or(Error::Unavailable)?.to_owned();
        one(&mut c,"SELECT jsonb_build_object('id',id) FROM task_runs WHERE id=$1 AND task_id=$2 AND tenant_id=$3",&[Some(&run_id),text(&old,"task_id")?,Some(scope.tenant)])?.ok_or(Error::Conflict)?;
        let task = AgentTask::from_row(&task, now).map_err(|_| Error::Unavailable)?;
        authorize(&parent, &workspace)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(Admitted {
            task,
            run_id,
            created: false,
        });
    }
    // A legacy task may have been created before the journal existed.
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM tasks WHERE tenant_id=$1 AND metadata->>'forgejo_work_key'=$2 LIMIT 1",&[Some(scope.tenant),Some(&draft.work_key)])?.is_some(){return Err(Error::Conflict);}
    super::knative_cleanup::check_new_work(&mut c, scope.tenant, &draft.workspace)?;
    let budget = one(
        &mut c,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(scope.tenant), Some(&now.isoformat())],
    )?
    .ok_or(Error::Forbidden)?;
    if budget.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    let quota = one(
        &mut c,
        "SELECT jsonb_build_object('allowed',allowed) FROM check_user_task_limits($1)",
        &[Some(scope.user)],
    )?
    .ok_or(Error::Forbidden)?;
    if quota.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    if let Some(worker) = text(&draft.metadata, "target_worker_id")? {
        one(&mut c,"SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 FOR SHARE",&[Some(worker),Some(scope.tenant)])?.ok_or(Error::Forbidden)?;
    }
    let target = text(&draft.metadata, "target_agent_name")?;
    if target.is_some_and(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control)) {
        return Err(Error::Invalid);
    }
    let capabilities=match draft.metadata.get("required_capabilities") {
        None|Some(Value::Null)=>Value::Array(vec![]),
        Some(Value::Array(v)) if v.len()<=64 && v.iter().all(|v|matches!(v,Value::String(s) if !s.is_empty() && s.len()<=255 && !s.chars().any(char::is_control)))=>Value::Array(v.clone()),
        _=>return Err(Error::Invalid),
    };
    let task_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let run_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let date = now.isoformat();
    let task=one(&mut c,"WITH t AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,model,priority,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,$10,$6,$7::integer,$8::jsonb,'pending',$9::timestamptz,$9::timestamptz) RETURNING *) SELECT to_jsonb(t) FROM t",&[Some(&task_id),Some(scope.tenant),Some(&draft.workspace),Some(&draft.title),Some(&draft.prompt),Some(options.model),Some(&options.priority.to_string()),Some(&json::encode(&Value::Object(draft.metadata.clone()))),Some(&date),Some(if fix {"build"} else {"review"})])?.ok_or(Error::Unavailable)?;
    c.query("INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,priority,model_ref,task_timeout_seconds,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,$4,'queued',$5::integer,$6,$7::integer,$8,$9::jsonb,$10::timestamptz,$10::timestamptz)",&[Some(&run_id),Some(&task_id),Some(scope.tenant),Some(scope.user),Some(&options.priority.to_string()),Some(options.model),Some(&timeout.to_string()),target,Some(&json::encode(&capabilities)),Some(&date)]).map_err(|_|Error::Unavailable)?;
    c.query("INSERT INTO forgejo_review_admissions(tenant_id,work_key,parent_task_id,task_id,run_id,request) VALUES($1,$2,$3,$4,$5,$6::jsonb)",&[Some(scope.tenant),Some(&draft.work_key),Some(scope.parent),Some(&task_id),Some(&run_id),Some(&json::encode(&request))]).map_err(|_|Error::Unavailable)?;
    let task = AgentTask::from_row(&task, now).map_err(|_| Error::Unavailable)?;
    authorize(&parent, &workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Admitted {
        task,
        run_id,
        created: true,
    })
}
