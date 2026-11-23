//! One fix per published review, at most five fixes per PR/head. All local
//! admission state commits together; the caller supplies freshly verified proof.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_admission::Admitted,
    github_inbox::Binding,
    usage::Config,
};
use crate::{
    github::{completion::Proof, fix_plan, review_plan::Context},
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub fn admit(
    config: &Config,
    binding: &Binding<'_>,
    review_task: &str,
    proof: &Proof,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    // Serialize attempt accounting even when two reviews use different workspaces.
    one(
        &mut c,
        "SELECT to_jsonb(t) FROM tenants t WHERE id=$1 FOR UPDATE",
        &[Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let task = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(review_task), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let install = binding.installation.to_string();
    let row=one(&mut c,"SELECT jsonb_build_object('task',t.id,'run',r.id,'result',t.result,'error',t.error,'metadata',j.metadata) FROM github_review_admissions j JOIN tasks t ON t.id=j.task_id AND t.tenant_id=j.tenant_id AND t.workspace_id=j.workspace_id JOIN task_runs r ON r.id=j.run_id AND r.task_id=t.id AND r.tenant_id=j.tenant_id WHERE j.tenant_id=$1 AND j.installation_id=$2::bigint AND j.repository=$3 AND j.workspace_id=$4 AND t.id=$5 AND t.status='completed' AND r.status='completed' FOR SHARE OF r,j",&[Some(binding.tenant),Some(&install),Some(binding.repository),Some(binding.workspace),Some(review_task)])?.ok_or(Error::Conflict)?;
    let completed = super::github_review_completed::completed(&row, binding)?;
    if proof.number != completed.number
        || proof.head != completed.head
        || proof.branch != completed.branch
    {
        return Err(Error::Conflict);
    }
    let operation = format!("review:{review_task}");
    let publication=one(&mut c,"SELECT to_jsonb(p) FROM github_review_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 AND state='sent' FOR SHARE",&[Some(binding.tenant),Some(&install),Some(binding.repository),Some(&operation)])?.ok_or(Error::Conflict)?;
    if text(&publication, "workspace_id")? != Some(binding.workspace)
        || text(&publication, "worker")? != Some(binding.worker)
        || text(&publication, "model")? != Some(binding.model)
        || text(&publication, "body")? != Some(&completed.publication.body)
        || text(&publication, "commit_sha")? != Some(&completed.head)
        || publication.get("pr_number") != Some(&Value::from(completed.number))
        || !matches!(
            text(&publication, "event")?,
            Some("REQUEST_CHANGES" | "COMMENT")
        )
    {
        return Err(Error::Conflict);
    }
    let prior = match row.get("metadata") {
        Some(Value::Object(o)) => o,
        _ => return Err(Error::Invalid),
    };
    let existing = one(
        &mut c,
        "SELECT to_jsonb(j) FROM github_fix_admissions j WHERE tenant_id=$1 AND review_task_id=$2 FOR UPDATE",
        &[Some(binding.tenant), Some(review_task)],
    )?;
    let number = proof.number.to_string();
    let attempt = if let Some(ref receipt) = existing {
        number_field(receipt, "attempt")?
    } else {
        let count=one(&mut c,"SELECT jsonb_build_object('attempt',COALESCE(MAX(attempt),0)+1) FROM github_fix_admissions WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND pr_number=$4::bigint AND head_sha=$5",&[Some(binding.tenant),Some(&install),Some(binding.repository),Some(&number),Some(&proof.head)])?.ok_or(Error::Unavailable)?;
        number_field(&count, "attempt")?
    };
    if attempt > fix_plan::MAX_ATTEMPTS {
        return Err(Error::Conflict);
    }
    let plan = fix_plan::build(
        &Context {
            repository: binding.repository,
            issue: number_field(prior, "issue_number")?,
            installation: binding.installation,
            parent_task: review_task,
            workspace: binding.workspace,
            worker: binding.worker,
            model: binding.model,
            actor: text(prior, "trigger_actor_login")?.unwrap_or(""),
        },
        proof,
        prior,
        text(&task, "result")?.unwrap_or(""),
        attempt,
    )
    .map_err(|_| Error::Conflict)?;
    let metadata = json::encode(&Value::Object(plan.metadata.clone()));
    if metadata.len() > 512 * 1024 {
        return Err(Error::Invalid);
    }
    if let Some(receipt) = existing {
        if text(&receipt, "review_run_id")? != Some(&completed.run)
            || receipt.get("metadata") != Some(&Value::Object(plan.metadata))
        {
            return Err(Error::Conflict);
        }
        let task = text(&receipt, "task_id")?
            .ok_or(Error::Conflict)?
            .to_owned();
        let run = text(&receipt, "run_id")?.ok_or(Error::Conflict)?.to_owned();
        one(&mut c,"SELECT jsonb_build_object('id',t.id) FROM tasks t JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=$1 AND r.id=$2 AND t.tenant_id=$3 AND t.workspace_id=$4",&[Some(&task),Some(&run),Some(binding.tenant),Some(binding.workspace)])?.ok_or(Error::Conflict)?;
        authorize(&workspace)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Admitted {
            task,
            run,
            created: false,
        });
    }
    super::knative_cleanup::check_new_work(&mut c, binding.tenant, binding.workspace)?;
    let date = now.isoformat();
    let budget = one(
        &mut c,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(binding.tenant), Some(&date)],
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
    one(&mut c,"WITH created AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,priority,model,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,'build',100,$6,$7::jsonb,'pending',$8::timestamptz,$8::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&task),Some(binding.tenant),Some(binding.workspace),Some(&plan.title),Some(&plan.prompt),Some(&plan.model),Some(&metadata),Some(&date)])?.ok_or(Error::Unavailable)?;
    one(&mut c,"WITH created AS (INSERT INTO task_runs(id,task_id,tenant_id,status,dispatch_mode,task_timeout_seconds,priority,model_ref,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,'queued','fire_and_forget',604800,100,$4,$5,'[]'::jsonb,$6::timestamptz,$6::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&run),Some(&task),Some(binding.tenant),Some(&plan.model),Some(binding.worker),Some(&date)])?.ok_or(Error::Unavailable)?;
    one(&mut c,"WITH inserted AS (INSERT INTO github_fix_admissions(tenant_id,review_task_id,review_run_id,task_id,run_id,workspace_id,installation_id,repository,pr_number,head_sha,attempt,metadata,created_at) VALUES($1,$2,$3,$4,$5,$6,$7::bigint,$8,$9::bigint,$10,$11::integer,$12::jsonb,$13::timestamptz) RETURNING task_id) SELECT to_jsonb(inserted) FROM inserted",&[Some(binding.tenant),Some(review_task),Some(&completed.run),Some(&task),Some(&run),Some(binding.workspace),Some(&install),Some(binding.repository),Some(&number),Some(&proof.head),Some(&attempt.to_string()),Some(&metadata),Some(&date)])?.ok_or(Error::Unavailable)?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Admitted {
        task,
        run,
        created: true,
    })
}
fn number_field(row: &Object, key: &str) -> Result<u64, Error> {
    match row.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
