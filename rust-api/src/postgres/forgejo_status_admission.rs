//! One clone-and-build admission per repository/PR/head/status context.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_prepare_admission::Admitted,
    forgejo_status_resolution as resolution,
    usage::Config,
};
use crate::{
    forgejo::{issue_plan, status_plan, status_target},
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub struct Sources<'a> {
    pub enabled: bool,
    pub status: &'a status_target::Client,
    pub checkout: &'a issue_plan::Client,
}
/// Resolve and verify the live PR before admitting its pinned preparation task.
/// All local task, run and deduplication records commit together. The configured
/// checkout client verifies repository identity and refuses fork destinations.
pub fn admit(
    config: &Config,
    b: &Binding<'_>,
    digest: &str,
    sources: &Sources<'_>,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    let target = resolution::resolve(
        config,
        b,
        digest,
        sources.enabled,
        sources.status,
        &mut authorize,
    )?
    .ok_or(Error::Conflict)?;
    let saved = resolution::snapshot(config, b, digest, &mut authorize)?;
    let mut denied = None;
    let checkout = sources.checkout.resolve(target.number, true, || {
        match resolution::snapshot(config, b, digest, &mut authorize) {
            Ok(current) if current == saved => Ok(()),
            result => {
                denied = Some(result.err().unwrap_or(Error::Conflict));
                Err(issue_plan::Error::Forbidden)
            }
        }
    });
    if let Some(error) = denied {
        return Err(error);
    }
    let checkout = checkout.map_err(|e| match e {
        issue_plan::Error::Unavailable => Error::Unavailable,
        issue_plan::Error::Forbidden | issue_plan::Error::Fork => Error::Forbidden,
        _ => Error::Conflict,
    })?;
    let Some(Value::Object(intent)) = saved.get("intent") else {
        return Err(Error::Invalid);
    };
    let plan = status_plan::build(
        &status_plan::Context {
            repository: b.repository,
            workspace: b.workspace,
            worker: b.worker,
            model: b.model,
            receipt: digest,
            intent,
        },
        &target,
        &checkout,
    )
    .map_err(|_| Error::Conflict)?;
    let context = text(intent, "context")?.ok_or(Error::Invalid)?;
    let number = target.number.to_string();
    let mut c = resolution::begin(config)?;
    one(
        &mut c,
        "SELECT to_jsonb(t) FROM tenants t WHERE id=$1 FOR UPDATE",
        &[Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let (current, workspace) = resolution::read(&mut c, b, digest)?;
    if current != saved {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    let paused = || super::forgejo_recovery_runtime::paused(b.repository, target.number);
    if paused() {
        return Err(Error::Conflict);
    }
    let previous = one(
        &mut c,
        "SELECT to_jsonb(a) FROM forgejo_status_admissions a WHERE tenant_id=$1 AND repository=$2 AND pull_request_number=$3::bigint AND head_sha=$4 AND status_context=$5 FOR UPDATE",
        &[
            Some(b.tenant),
            Some(b.repository),
            Some(&number),
            Some(&target.head),
            Some(context),
        ],
    )?;
    if let Some(previous) = previous {
        for (key, expected) in [
            ("workspace_id", b.workspace),
            ("worker", b.worker),
            ("model", b.model),
            ("clone_url", checkout.clone_url.as_str()),
            ("branch", target.branch.as_str()),
        ] {
            if text(&previous, key)? != Some(expected) {
                return Err(Error::Conflict);
            }
        }
        let task = text(&previous, "task_id")?
            .ok_or(Error::Conflict)?
            .to_owned();
        let run = text(&previous, "run_id")?
            .ok_or(Error::Conflict)?
            .to_owned();
        one(&mut c,"SELECT jsonb_build_object('id',t.id) FROM tasks t JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=$1 AND r.id=$2 AND t.tenant_id=$3 AND t.workspace_id=$4 AND t.agent_type='clone_repo'",&[Some(&task),Some(&run),Some(b.tenant),Some(b.workspace)])?.ok_or(Error::Conflict)?;
        authorize(&workspace)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Admitted {
            task,
            run,
            created: false,
        });
    }
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM tasks WHERE tenant_id=$1 AND workspace_id=$2 AND status IN ('pending','queued','assigned','running','working','input-required') LIMIT 1",&[Some(b.tenant),Some(b.workspace)])?.is_some(){return Err(Error::Conflict)}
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
    let metadata = json::encode(&Value::Object(plan.metadata));
    one(&mut c,"WITH created AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,priority,model,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,'clone_repo',500,$6,$7::jsonb,'pending',$8::timestamptz,$8::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&task),Some(b.tenant),Some(b.workspace),Some(&plan.title),Some(&plan.prompt),Some(b.model),Some(&metadata),Some(&date)])?.ok_or(Error::Unavailable)?;
    one(&mut c,"WITH created AS (INSERT INTO task_runs(id,task_id,tenant_id,status,dispatch_mode,task_timeout_seconds,priority,model_ref,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,'queued','fire_and_forget',604800,500,$4,$5,'[]'::jsonb,$6::timestamptz,$6::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&run),Some(&task),Some(b.tenant),Some(b.model),Some(b.worker),Some(&date)])?.ok_or(Error::Unavailable)?;
    c.query("INSERT INTO forgejo_status_admissions(tenant_id,repository,pull_request_number,head_sha,status_context,payload_digest,workspace_id,worker,model,clone_url,branch,task_id,run_id) VALUES($1,$2,$3::bigint,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",&[Some(b.tenant),Some(b.repository),Some(&number),Some(&target.head),Some(context),Some(digest),Some(b.workspace),Some(b.worker),Some(b.model),Some(&checkout.clone_url),Some(&target.branch),Some(&task),Some(&run)]).map_err(|_|Error::Unavailable)?;
    if paused() {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Admitted {
        task,
        run,
        created: true,
    })
}
