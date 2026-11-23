//! Atomic inbox -> clone task/run admission. No network calls in this transaction.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    usage::Config,
};
use crate::{
    github::{
        checkout::Checkout,
        payload::Context,
        task_plan::{self, Routing},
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
fn number(row: &Object, key: &str) -> Result<u64, Error> {
    let Some(Value::Number(n)) = row.get(key) else {
        return Err(Error::Invalid);
    };
    n.as_str()
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)
}
fn required(row: &Object, key: &str) -> Result<String, Error> {
    text(row, key)?.map(str::to_owned).ok_or(Error::Invalid)
}
/// Binding must be operator-controlled. Authorize must revalidate the service
/// identity, task creation permission, and write access to the locked workspace.
pub fn admit(
    config: &Config,
    binding: &Binding<'_>,
    digest: &str,
    checkout: &Checkout,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || binding.installation == 0
        || binding.installation > i64::MAX as u64
    {
        return Err(Error::Invalid);
    };
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    // Serialize admissions for a tenant before checking active GitHub work.
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let installation = binding.installation.to_string();
    let args = [
        Some(binding.tenant),
        Some(installation.as_str()),
        Some(binding.repository),
        Some(digest),
    ];
    let receipt=one(&mut c,"SELECT to_jsonb(i) FROM github_mention_inbox i WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND payload_digest=$4 FOR UPDATE",&args)?.ok_or(Error::Forbidden)?;
    if text(&receipt, "workspace_id")? != Some(binding.workspace)
        || text(&receipt, "worker")? != Some(binding.worker)
        || text(&receipt, "model")? != Some(binding.model)
    {
        return Err(Error::Conflict);
    };
    if let Some(task) = text(&receipt, "task_id")? {
        let run = text(&receipt, "run_id")?.ok_or(Error::Conflict)?;
        one(&mut c,"SELECT jsonb_build_object('id',t.id) FROM tasks t JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=$1 AND r.id=$2 AND t.tenant_id=$3 AND t.workspace_id=$4",&[Some(task),Some(run),Some(binding.tenant),Some(binding.workspace)])?.ok_or(Error::Conflict)?;
        authorize(&workspace)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Admitted {
            task: task.into(),
            run: run.into(),
            created: false,
        });
    }
    if receipt
        .get("consumed_at")
        .is_some_and(|v| v != &Value::Null)
    {
        return Err(Error::Conflict);
    };
    let Some(Value::Object(context)) = receipt.get("context") else {
        return Err(Error::Invalid);
    };
    let context = Context {
        installation_id: binding.installation,
        repository: binding.repository.into(),
        issue_number: number(context, "issue_number")?,
        pr_number: match context.get("pr_number") {
            None | Some(Value::Null) => None,
            _ => Some(number(context, "pr_number")?),
        },
        comment_id: number(context, "comment_id")?,
        body: required(context, "body")?,
        fix_requested: context.get("fix_requested") == Some(&Value::Bool(true)),
        path: required(context, "path")?,
        diff_hunk: required(context, "diff_hunk")?,
        actor: required(context, "actor")?,
    };
    let plan = task_plan::build(
        &context,
        checkout,
        &Routing {
            workspace: binding.workspace,
            worker: binding.worker,
            model: binding.model,
        },
    )
    .map_err(|_| Error::Invalid)?;
    let issue = context.issue_number.to_string();
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM tasks WHERE tenant_id=$1 AND metadata->>'source'='github-app' AND metadata->>'repo'=$2 AND (metadata->>'issue_number'=$3 OR metadata->>'pr_number'=$3) AND status IN ('pending','queued','assigned','running') LIMIT 1",&[Some(binding.tenant),Some(binding.repository),Some(&issue)])?.is_some() {return Err(Error::Conflict)};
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
    };
    let task = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let run = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let metadata = json::encode(&Value::Object(plan.metadata));
    if metadata.len() > 512 * 1024 {
        return Err(Error::Invalid);
    };
    one(&mut c,"WITH created AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,priority,model,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,'clone_repo',100,$6,$7::jsonb,'pending',$8::timestamptz,$8::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&task),Some(binding.tenant),Some(binding.workspace),Some(&plan.title),Some(&plan.prompt),Some(&plan.model),Some(&metadata),Some(&date)])?.ok_or(Error::Unavailable)?;
    one(&mut c,"WITH created AS (INSERT INTO task_runs(id,task_id,tenant_id,status,dispatch_mode,task_timeout_seconds,priority,model_ref,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,'queued','fire_and_forget',604800,100,$4,$5,'[]'::jsonb,$6::timestamptz,$6::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&run),Some(&task),Some(binding.tenant),Some(&plan.model),Some(binding.worker),Some(&date)])?.ok_or(Error::Unavailable)?;
    one(&mut c,"WITH updated AS (UPDATE github_mention_inbox SET task_id=$5,run_id=$6,consumed_at=$7::timestamptz,admission_metadata=$8::jsonb WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND payload_digest=$4 RETURNING task_id) SELECT to_jsonb(updated) FROM updated",&[args[0],args[1],args[2],args[3],Some(&task),Some(&run),Some(&date),Some(&metadata)])?.ok_or(Error::Unavailable)?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Admitted {
        task,
        run,
        created: true,
    })
}
