//! Admit a direct native workflow review or fix and its Dispatched event atomically.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_prepare_admission::Admitted,
    forgejo_workflow_journal::{self as journal, Delivery},
    usage::Config,
};
use crate::{
    forgejo::{
        client::Client,
        fix_handoff,
        issue_plan::Plan,
        publisher,
        pull_request::PullRequest,
        pull_reviews::PullReview,
        review_handoff,
        workflow::{Event, Phase, Stage, Verdict},
    },
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub fn admit(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    now: &Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    admit_stage(config, b, key, target, now, Stage::Review, authorize)
}
pub fn admit_fix(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    now: &Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    admit_stage(config, b, key, target, now, Stage::Fix, authorize)
}
#[allow(clippy::too_many_arguments)]
fn admit_stage(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    now: &Timestamp,
    stage: Stage,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    let (stage_name, agent_type) = if stage == Stage::Fix {
        ("fix", "build")
    } else {
        ("review", "review")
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
    if matches!(snapshot.state.phase(), Phase::Wait(s) | Phase::Cancel { stage: s, .. } if *s == stage)
    {
        let task = snapshot.state.active_task();
        let row=one(&mut c,"SELECT jsonb_build_object('run',r.id) FROM tasks t JOIN task_runs r ON r.id=t.metadata->>'workflow_run_id' AND r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=$1 AND t.tenant_id=$2 AND t.workspace_id=$3 AND t.metadata->>'native_workflow_receipt'=$4 AND t.metadata->>'workflow_stage'=$5 AND t.agent_type=$6",&[Some(task),Some(b.tenant),Some(b.workspace),Some(key),Some(stage_name),Some(agent_type)])?.ok_or(Error::Conflict)?;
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
    let parent_id = if stage == Stage::Fix {
        snapshot.state.review_task()
    } else {
        snapshot.state.parent_task()
    };
    let parent=one(&mut c,"SELECT to_jsonb(t) FROM tasks t JOIN task_runs r ON r.id=t.metadata->>'workflow_run_id' AND r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=$1 AND t.tenant_id=$2 AND t.workspace_id=$3 AND t.status='completed' AND r.status='completed' FOR SHARE OF t,r",&[Some(parent_id),Some(b.tenant),Some(b.workspace)])?.ok_or(Error::Conflict)?;
    let Some(Value::Object(meta)) = parent.get("metadata") else {
        return Err(Error::Conflict);
    };
    if text(meta, "native_workflow_receipt")? != Some(key)
        || meta.get("workflow_attempt") != Some(&u64::from(snapshot.state.attempt()).into())
    {
        return Err(Error::Forbidden);
    }
    let saved=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_workflow_review_targets t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(snapshot.state.parent_task())])?.ok_or(Error::Conflict)?;
    if text(&saved, "gateway")? != Some(target.address.to_string().as_str()) {
        return Err(Error::Conflict);
    }
    let Some(Value::Object(value)) = saved.get("snapshot") else {
        return Err(Error::Conflict);
    };
    let pr = PullRequest::from_snapshot(value.clone()).map_err(|_| Error::Conflict)?;
    let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = Plan::from_object(&plan).map_err(|_| Error::Conflict)?;
    if plan.clone_url != target.clone_url || pr.branch != plan.work_branch {
        return Err(Error::Conflict);
    }
    if super::forgejo_recovery_runtime::paused(b.repository, plan.number)
        || super::forgejo_recovery_runtime::paused(b.repository, pr.number)
    {
        return Err(Error::Forbidden);
    }
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let creation=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_task_creation t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    if meta.get("forgejo_agent_task_id") != creation.get("remote_task_id") {
        return Err(Error::Conflict);
    }
    let remote = match creation.get("remote_task_id") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?,
        _ => return Err(Error::Conflict),
    };
    let client = Client::new(target.address, target.token, b.repository, remote)
        .map_err(|_| Error::Invalid)?;
    let mut denied = None;
    let fresh = client.bound_pull_request(pr.number, &pr.branch, || {
        authorize(&workspace).map_err(|e| {
            denied = Some(e);
            publisher::Error::Unavailable
        })
    });
    if let Some(error) = denied {
        return Err(error);
    }
    if fresh.map_err(|_| Error::Unavailable)?.head_sha != pr.head_sha {
        return Err(Error::Conflict);
    }
    let mut draft = if stage == Stage::Fix {
        if snapshot.state.review_verdict() != Some(Verdict::ChangesRequested) {
            return Err(Error::Conflict);
        }
        let receipt = one(&mut c, "SELECT to_jsonb(d) FROM forgejo_review_deliveries d WHERE tenant_id=$1 AND task_id=$2 AND state='delivered' AND review_id IS NOT NULL", &[Some(b.tenant), Some(parent_id)])?.ok_or(Error::Conflict)?;
        let result = text(&parent, "result")?.unwrap_or("");
        if result.len() > 1_048_576 {
            return Err(Error::Conflict);
        }
        let review = PullReview::new(
            parent_id,
            &pr.head_sha,
            result,
            text(&parent, "error")?.unwrap_or(""),
        )
        .map_err(|_| Error::Conflict)?;
        if receipt.get("remote_task_id") != creation.get("remote_task_id")
            || receipt.get("issue_number") != Some(&pr.number.into())
            || text(&receipt, "body")? != Some(review.body())
            || text(&receipt, "head_sha")? != Some(review.head())
            || text(&receipt, "requested_event")? != Some(review.event())
            || text(&receipt, "repository")? != Some(b.repository)
            || text(&receipt, "gateway")? != Some(target.address.to_string().as_str())
        {
            return Err(Error::Conflict);
        }
        let history = one(&mut c, "SELECT jsonb_build_object('attempts',count(*)::text,'active',COALESCE(bool_or(status IN ('pending','queued','assigned','running','working','input-required')),false),'handled',COALESCE(bool_or(metadata->>'review_task_id'=$5),false)) FROM tasks WHERE tenant_id=$1 AND metadata->>'source'='forgejo-webhook' AND metadata->>'workflow_stage'='fix' AND metadata->>'repo'=$2 AND metadata->>'pr_number'=$3 AND lower(metadata->>'pr_head_sha')=lower($4)", &[Some(b.tenant), Some(b.repository), Some(&pr.number.to_string()), Some(&pr.head_sha), Some(parent_id)])?.ok_or(Error::Conflict)?;
        fix_handoff::prepare(
            &parent,
            b.repository,
            &pr,
            &fix_handoff::History {
                attempts: text(&history, "attempts")?
                    .ok_or(Error::Conflict)?
                    .parse()
                    .map_err(|_| Error::Conflict)?,
                active: history.get("active") == Some(&Value::Bool(true)),
                review_already_handled: history.get("handled") == Some(&Value::Bool(true)),
            },
        )
        .map_err(|_| Error::Conflict)?
    } else {
        review_handoff::prepare(&parent, b.repository, &pr).map_err(|_| Error::Conflict)?
    };
    if draft.workspace != b.workspace {
        return Err(Error::Forbidden);
    }
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM tasks WHERE tenant_id=$1 AND (metadata->>'forgejo_work_key'=$2 OR (workspace_id=$3 AND status IN ('pending','queued','assigned','running','working','input-required'))) LIMIT 1",&[Some(b.tenant),Some(&draft.work_key),Some(b.workspace)])?.is_some() {return Err(Error::Conflict);}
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
    for (key, value) in [
        ("native_workflow_receipt", Value::String(key.into())),
        (
            "workflow_attempt",
            u64::from(snapshot.state.attempt()).into(),
        ),
        ("workflow_run_id", Value::String(run.clone())),
    ] {
        draft.metadata.insert(key.into(), value);
    }
    c.query("INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,model,priority,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,$9,$6,100,$7::jsonb,'pending',$8::timestamptz,$8::timestamptz)",&[Some(&task),Some(b.tenant),Some(b.workspace),Some(&draft.title),Some(&draft.prompt),Some(b.model),Some(&json::encode(&Value::Object(draft.metadata))),Some(&date),Some(agent_type)]).map_err(|_|Error::Unavailable)?;
    c.query("INSERT INTO task_runs(id,task_id,tenant_id,status,dispatch_mode,task_timeout_seconds,priority,model_ref,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,'queued','fire_and_forget',604800,100,$4,$5,'[]'::jsonb,$6::timestamptz,$6::timestamptz)",&[Some(&run),Some(&task),Some(b.tenant),Some(b.model),Some(b.worker),Some(&date)]).map_err(|_|Error::Unavailable)?;
    journal::advance_on(
        &mut c,
        b,
        key,
        Some(Delivery {
            id: &format!(
                "{stage_name}:{}:{}",
                snapshot.state.attempt(),
                snapshot.state.fix_round()
            ),
            expected_revision: snapshot.revision,
            event: &Event::Dispatched(task.clone()),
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
