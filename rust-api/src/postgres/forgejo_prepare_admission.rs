//! Atomically admit direct preparation/code tasks and workflow dispatch events.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_workflow_journal::{self as journal, Delivery},
    usage::Config,
};
use crate::{
    forgejo::{
        issue_plan::Plan,
        workflow::{Event, Phase, Stage},
    },
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub struct Admitted {
    pub task: String,
    pub run: String,
    pub created: bool,
}
pub fn admit(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    now: &Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    admit_stage(config, b, key, now, Stage::Prepare, authorize)
}
pub fn admit_code(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    now: &Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    admit_stage(config, b, key, now, Stage::Code, authorize)
}
fn admit_stage(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    now: &Timestamp,
    stage: Stage,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    let (stage_name, agent_type) = match stage {
        Stage::Prepare => ("prepare", "clone_repo"),
        Stage::Code => ("code", "build"),
        _ => return Err(Error::Invalid),
    };
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    if matches!(snapshot.state.phase(),Phase::Wait(current)|Phase::Cancel{stage:current,..} if *current==stage)
    {
        let task = snapshot.state.active_task();
        let row=one(&mut c,"SELECT jsonb_build_object('run',r.id) FROM tasks t JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id AND r.id=t.metadata->>'workflow_run_id' WHERE t.id=$1 AND t.tenant_id=$2 AND t.workspace_id=$3 AND t.metadata->>'native_workflow_receipt'=$4 AND t.agent_type=$5 AND t.metadata->>'workflow_stage'=$6",&[Some(task),Some(b.tenant),Some(b.workspace),Some(key),Some(agent_type),Some(stage_name)])?.ok_or(Error::Conflict)?;
        let run = text(&row, "run")?.ok_or(Error::Conflict)?.to_owned();
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Admitted {
            task: task.into(),
            run,
            created: false,
        });
    }
    if snapshot.state.phase() != &Phase::Dispatch(stage) {
        return Err(Error::Conflict);
    }
    let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = Plan::from_object(&plan).map_err(|_| Error::Unavailable)?;
    let creation=one(&mut c,"SELECT to_jsonb(r) FROM forgejo_task_creation r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    if stage == Stage::Code {
        let parent = snapshot.state.parent_task();
        let row=one(&mut c,"SELECT to_jsonb(t) FROM tasks t JOIN task_runs r ON r.id=t.metadata->>'workflow_run_id' AND r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=$1 AND t.tenant_id=$2 AND t.workspace_id=$3 AND t.status='completed' AND r.status='completed' FOR SHARE OF t,r",&[Some(parent),Some(b.tenant),Some(b.workspace)])?.ok_or(Error::Conflict)?;
        let Some(Value::Object(m)) = row.get("metadata") else {
            return Err(Error::Conflict);
        };
        if text(m, "source")? != Some("forgejo-webhook")
            || text(m, "repo")? != Some(b.repository)
            || text(m, "native_workflow_receipt")? != Some(key)
            || text(m, "workflow_stage")? != Some("prepare")
            || m.get("workflow_attempt") != Some(&u64::from(snapshot.state.attempt()).into())
            || m.get("forgejo_agent_task_id") != creation.get("remote_task_id")
            || text(m, "pr_head_sha")? != Some(plan.head_sha.as_str())
            || text(m, "git_url")? != Some(plan.clone_url.as_str())
            || text(m, "git_branch")? != Some(plan.checkout_branch.as_str())
            || text(m, "branch_name")? != Some(plan.work_branch.as_str())
        {
            return Err(Error::Conflict);
        }
    }
    let remote = creation
        .get("remote_task_id")
        .filter(|v| matches!(v, Value::Number(_)))
        .ok_or(Error::Conflict)?
        .clone();
    if super::forgejo_recovery_runtime::paused(b.repository, plan.number)
        || (plan.pull_request > 0
            && super::forgejo_recovery_runtime::paused(b.repository, plan.pull_request))
    {
        return Err(Error::Forbidden);
    }
    // Tenant lock serializes admission checks; do not run competing writers for
    // one source issue in the shared workspace.
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM tasks WHERE tenant_id=$1 AND (workspace_id=$4 OR (metadata->>'source'='forgejo-webhook' AND metadata->>'repo'=$2 AND metadata->>'issue_number'=$3)) AND status IN ('pending','queued','assigned','running','working','input-required') LIMIT 1",&[Some(b.tenant),Some(b.repository),Some(&plan.number.to_string()),Some(b.workspace)])?.is_some(){return Err(Error::Conflict)}
    super::knative_cleanup::check_new_work(&mut c, b.tenant, b.workspace)?;
    let date = now.isoformat();
    let budget = one(
        &mut c,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(b.tenant), Some(&date)],
    )?
    .ok_or(Error::Forbidden)?;
    if budget.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    let task = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let run = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let mut metadata = Object::from([
        ("source".into(), Value::String("forgejo-webhook".into())),
        ("repo".into(), Value::String(b.repository.into())),
        ("workspace_id".into(), Value::String(b.workspace.into())),
        ("issue_number".into(), plan.number.into()),
        ("pr_number".into(), plan.pull_request.into()),
        ("forgejo_agent_task_id".into(), remote),
        ("workflow_stage".into(), Value::String(stage_name.into())),
        (
            "workflow_attempt".into(),
            u64::from(snapshot.state.attempt()).into(),
        ),
        ("workflow_run_id".into(), Value::String(run.clone())),
        ("native_workflow_receipt".into(), Value::String(key.into())),
        ("git_url".into(), Value::String(plan.clone_url)),
        ("git_branch".into(), Value::String(plan.checkout_branch)),
        (
            "branch_name".into(),
            Value::String(plan.work_branch.clone()),
        ),
        ("pr_head_sha".into(), Value::String(plan.head_sha)),
        ("target_agent_name".into(), Value::String(b.worker.into())),
        ("model_ref".into(), Value::String(b.model.into())),
    ]);
    let (title, prompt) = if stage == Stage::Code {
        metadata.insert(
            "parent_task_id".into(),
            Value::String(snapshot.state.parent_task().into()),
        );
        metadata.insert("worker_personality".into(), Value::String("builder".into()));
        let Some(Value::Object(payload)) = creation.get("payload") else {
            return Err(Error::Conflict);
        };
        let prompt = text(payload, "prompt")?
            .filter(|p| !p.is_empty() && p.len() <= 256 * 1024 && !p.contains('\0'))
            .ok_or(Error::Invalid)?;
        let prompt = if plan.pull_request == 0 {
            let saved=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_triage_context t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
            if text(&saved, "gateway")? != text(&creation, "gateway")? {
                return Err(Error::Conflict);
            }
            let prefix = text(&saved, "prefix")?.ok_or(Error::Conflict)?;
            if prefix.len() > 64 * 1024 {
                return Err(Error::Invalid);
            }
            format!("{prefix}{prompt}")
        } else {
            prompt.to_owned()
        };
        (format!("Work Forgejo task #{}", plan.number), prompt)
    } else {
        (
            format!("Prepare Forgejo task #{}", plan.number),
            format!(
                "Clone or refresh {} on branch {} for Forgejo automation.",
                b.repository, plan.work_branch
            ),
        )
    };
    c.query("INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,priority,model,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,$9,100,$6,$7::jsonb,'pending',$8::timestamptz,$8::timestamptz)",&[Some(&task),Some(b.tenant),Some(b.workspace),Some(&title),Some(&prompt),Some(b.model),Some(&json::encode(&Value::Object(metadata))),Some(&date),Some(agent_type)]).map_err(|_|Error::Unavailable)?;
    c.query("INSERT INTO task_runs(id,task_id,tenant_id,status,dispatch_mode,task_timeout_seconds,priority,model_ref,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,'queued','fire_and_forget',604800,100,$4,$5,'[]'::jsonb,$6::timestamptz,$6::timestamptz)",&[Some(&run),Some(&task),Some(b.tenant),Some(b.model),Some(b.worker),Some(&date)]).map_err(|_|Error::Unavailable)?;
    let event = Event::Dispatched(task.clone());
    journal::advance_on(
        &mut c,
        b,
        key,
        Some(Delivery {
            id: &format!("{stage_name}:{}", snapshot.state.attempt()),
            expected_revision: snapshot.revision,
            event: &event,
        }),
        &mut authorize,
    )?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Admitted {
        task,
        run,
        created: true,
    })
}
