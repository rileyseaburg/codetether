//! Queue verified author-session remediation and its workflow event atomically.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_prepare_admission::Admitted,
    forgejo_remediation_creation::Target,
    forgejo_workflow_journal::{self as journal, Delivery},
    usage::Config,
};
use crate::{
    forgejo::{
        remediation::Request,
        workflow::{Event, Phase, Stage},
    },
    http::client::LocalClient,
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
use std::time::Duration;

pub fn admit(
    config: &Config,
    b: &Binding<'_>,
    request: &Request,
    target: &Target<'_>,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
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
    // Take the upgradeable source lock before the journal lock.
    one(&mut c,"SELECT to_jsonb(r) FROM forgejo_remediation_inbox r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3 FOR UPDATE",&[Some(b.tenant),Some(b.repository),Some(request.head())])?.ok_or(Error::Conflict)?;
    let snapshot =
        journal::advance_remediation_on(&mut c, b, request.head(), None, &mut authorize)?;
    let creation=one(&mut c,"SELECT to_jsonb(r) FROM forgejo_remediation_creation r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3 FOR SHARE",&[Some(b.tenant),Some(b.repository),Some(request.head())])?.ok_or(Error::Conflict)?;
    if text(&creation, "gateway")? != Some(target.address.to_string().as_str())
        || creation.get("payload") != Some(&request.creation_payload())
    {
        return Err(Error::Conflict);
    }
    if matches!(
        snapshot.state.phase(),
        Phase::Wait(Stage::Remediate)
            | Phase::Cancel {
                stage: Stage::Remediate,
                ..
            }
    ) {
        let task = snapshot.state.active_task();
        let row=one(&mut c,"SELECT jsonb_build_object('run',r.id) FROM tasks t JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id AND r.id=t.metadata->>'workflow_run_id' WHERE t.id=$1 AND t.tenant_id=$2 AND t.workspace_id=$3 AND t.agent_type='build' AND t.metadata->>'source'='forgejo-pr-review' AND t.metadata->>'workflow_stage'='remediate' AND t.metadata->>'native_workflow_receipt'=$4 AND t.metadata->>'workflow_attempt'=$5",&[Some(task),Some(b.tenant),Some(b.workspace),Some(request.head()),Some(&snapshot.state.attempt().to_string())])?.ok_or(Error::Conflict)?;
        let run = text(&row, "run")?.ok_or(Error::Conflict)?.to_owned();
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Admitted {
            task: task.into(),
            run,
            created: false,
        });
    }
    if snapshot.state.phase() != &Phase::Dispatch(Stage::Remediate) {
        return Err(Error::Conflict);
    }
    let verifier = LocalClient::new(target.address, Duration::from_secs(30))
        .map_err(|_| Error::Invalid)?
        .with_token(target.token)
        .map_err(|_| Error::Invalid)?;
    super::forgejo_remediation_verification::verify_on(
        &mut c,
        b,
        request,
        &verifier,
        &target.key,
        &mut authorize,
    )?;
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM tasks WHERE tenant_id=$1 AND workspace_id=$2 AND status IN ('pending','queued','assigned','running','working','input-required') LIMIT 1",&[Some(b.tenant),Some(b.workspace)])?.is_some() {return Err(Error::Conflict);}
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
    let mut metadata = request.claimed_metadata();
    for (name, value) in [
        ("source", Value::String("forgejo-pr-review".into())),
        ("workflow_stage", Value::String("remediate".into())),
        ("repo", Value::String(b.repository.into())),
        ("workspace_id", Value::String(b.workspace.into())),
        ("pr_number", request.pull_request().into()),
        ("issue_number", request.pull_request().into()),
        ("pr_head_sha", Value::String(request.head().into())),
        (
            "forgejo_agent_task_id",
            creation
                .get("remote_task_id")
                .ok_or(Error::Conflict)?
                .clone(),
        ),
        (
            "workflow_attempt",
            u64::from(snapshot.state.attempt()).into(),
        ),
        ("workflow_run_id", Value::String(run.clone())),
        (
            "native_workflow_receipt",
            Value::String(request.head().into()),
        ),
        ("model_ref", Value::String(b.model.into())),
        ("preserve_session_workspace", Value::Bool(true)),
        ("provenance_verified", Value::Bool(true)),
    ] {
        metadata.insert(name.into(), value);
    }
    c.query("INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,priority,model,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,'build',500,$6,$7::jsonb,'pending',$8::timestamptz,$8::timestamptz)",&[Some(&task),Some(b.tenant),Some(b.workspace),Some(&format!("Remediate Forgejo PR #{}",request.pull_request())),Some(request.prompt()),Some(b.model),Some(&json::encode(&Value::Object(metadata))),Some(&date)]).map_err(|_|Error::Unavailable)?;
    c.query("INSERT INTO task_runs(id,task_id,tenant_id,status,dispatch_mode,task_timeout_seconds,priority,model_ref,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,'queued','fire_and_forget',604800,500,$4,$5,'[]'::jsonb,$6::timestamptz,$6::timestamptz)",&[Some(&run),Some(&task),Some(b.tenant),Some(b.model),Some(b.worker),Some(&date)]).map_err(|_|Error::Unavailable)?;
    journal::advance_remediation_on(
        &mut c,
        b,
        request.head(),
        Some(Delivery {
            id: &format!("remediate:{}", snapshot.state.attempt()),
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
