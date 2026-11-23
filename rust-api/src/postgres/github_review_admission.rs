//! Exactly one review admission per completed native build. The caller supplies
//! freshly verified remote proof; all local state and policy are rechecked here.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_admission::Admitted,
    github_inbox::Binding,
    github_success::{self, Candidate},
    usage::Config,
};
use crate::{
    github::{
        completion::Proof,
        review_plan::{self, Context},
    },
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub fn admit(
    config: &Config,
    binding: &Binding<'_>,
    expected: &Candidate,
    proof: &Proof,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    if proof.branch != expected.branch
        || proof.base_branch != expected.base_branch
        || proof.head.eq_ignore_ascii_case(&expected.original_head)
        || (expected.pull_request && proof.number != expected.number)
    {
        return Err(Error::Conflict);
    }
    let plan = review_plan::build(
        &Context {
            repository: binding.repository,
            issue: expected.number,
            installation: binding.installation,
            parent_task: &expected.task,
            workspace: binding.workspace,
            worker: binding.worker,
            model: binding.model,
            actor: &expected.actor,
        },
        proof,
    )
    .map_err(|_| Error::Invalid)?;
    let metadata = json::encode(&Value::Object(plan.metadata.clone()));
    if metadata.len() > 512 * 1024 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(&expected.task), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    one(
        &mut c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE id=$1 AND task_id=$2 AND tenant_id=$3 FOR SHARE",
        &[
            Some(&expected.run),
            Some(&expected.task),
            Some(binding.tenant),
        ],
    )?
    .ok_or(Error::Conflict)?;
    let install = binding.installation.to_string();
    let row = one(
        &mut c,
        include_str!("../../sql/github_successes.sql"),
        &[
            Some(binding.tenant),
            Some(&install),
            Some(binding.repository),
            Some(binding.workspace),
            Some(&expected.task),
            Some("true"),
        ],
    )?
    .ok_or(Error::Conflict)?;
    if github_success::candidate(&row, binding)? != *expected {
        return Err(Error::Conflict);
    }
    if let Some(receipt) = one(
        &mut c,
        "SELECT to_jsonb(j) FROM github_review_admissions j WHERE tenant_id=$1 AND parent_task_id=$2 FOR UPDATE",
        &[Some(binding.tenant), Some(&expected.task)],
    )? {
        if text(&receipt, "parent_run_id")? != Some(&expected.run)
            || text(&receipt, "workspace_id")? != Some(binding.workspace)
            || text(&receipt, "repository")? != Some(binding.repository)
            || receipt.get("installation_id") != Some(&Value::from(binding.installation))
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
    one(&mut c,"WITH created AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,priority,model,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,'review',100,$6,$7::jsonb,'pending',$8::timestamptz,$8::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&task),Some(binding.tenant),Some(binding.workspace),Some(&plan.title),Some(&plan.prompt),Some(&plan.model),Some(&metadata),Some(&date)])?.ok_or(Error::Unavailable)?;
    one(&mut c,"WITH created AS (INSERT INTO task_runs(id,task_id,tenant_id,status,dispatch_mode,task_timeout_seconds,priority,model_ref,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,'queued','fire_and_forget',604800,100,$4,$5,'[]'::jsonb,$6::timestamptz,$6::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&run),Some(&task),Some(binding.tenant),Some(&plan.model),Some(binding.worker),Some(&date)])?.ok_or(Error::Unavailable)?;
    one(&mut c,"WITH inserted AS (INSERT INTO github_review_admissions(tenant_id,parent_task_id,parent_run_id,task_id,run_id,workspace_id,installation_id,repository,metadata,created_at) VALUES($1,$2,$3,$4,$5,$6,$7::bigint,$8,$9::jsonb,$10::timestamptz) RETURNING task_id) SELECT to_jsonb(inserted) FROM inserted",&[Some(binding.tenant),Some(&expected.task),Some(&expected.run),Some(&task),Some(&run),Some(binding.workspace),Some(&install),Some(binding.repository),Some(&metadata),Some(&date)])?.ok_or(Error::Unavailable)?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Admitted {
        task,
        run,
        created: true,
    })
}
