//! Queue the stored continuation in the clone's completion transaction.
use super::{
    Session,
    execution_claim::{Error, one, text},
};
use crate::{
    conversations::worker_sync::WorkerIdentity,
    ids::Uuid,
    json::{self, Object, Value},
};

/// Caller holds the current worker and parent task locks. No remote I/O or commit.
pub(super) fn enqueue(
    c: &mut Session,
    worker: &WorkerIdentity,
    task: &Object,
    date: &str,
    job_scopes: &[crate::task_jobs::Scope],
) -> Result<Option<String>, Error> {
    if text(task, "agent_type")? != Some("clone_repo") {
        return Ok(None);
    }
    let Some(Value::Object(parent)) = task.get("metadata") else {
        return Ok(None);
    };
    let github = super::github_clone::admitted(c, worker, task, parent)?;
    if text(parent, "source")? == Some("github-app") && !github {
        return Ok(None);
    }
    let draft = match parent.get("post_clone_task") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(draft)) => draft,
        _ => return Err(Error::Invalid),
    };
    if parent
        .get("post_clone_followup_task_id")
        .is_some_and(|v| *v != Value::Null)
    {
        return Err(Error::Conflict);
    }
    if draft.iter().any(|(key, _)| {
        !matches!(
            key.as_str(),
            "title" | "prompt" | "agent_type" | "priority" | "model_ref" | "metadata"
        )
    }) {
        return Err(Error::Invalid);
    }
    let parent_id = text(task, "id")?.ok_or(Error::Invalid)?;
    // Parent task locking serializes completion; the durable record survives
    // edits to the convenience metadata pointer and administrative requeues.
    if one(c, "SELECT jsonb_build_object('task_id',task_id) FROM post_clone_admissions WHERE tenant_id=$1 AND parent_task_id=$2", &[Some(&worker.tenant),Some(parent_id)])?.is_some() {
        return Err(Error::Conflict);
    }
    let workspace = text(task, "workspace_id")?.ok_or(Error::Forbidden)?;
    one(c, "SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND worker_id=$3 FOR SHARE", &[Some(workspace),Some(&worker.tenant),Some(&worker.id)])?.ok_or(Error::Forbidden)?;
    super::knative_cleanup::check_new_work(c, &worker.tenant, workspace)?;
    let budget = one(
        c,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(&worker.tenant), Some(date)],
    )?
    .ok_or(Error::Forbidden)?;
    if budget.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    let title = field(draft, "title", "Continue after clone", 4096)?;
    let prompt = field(draft, "prompt", "", 512 * 1024)?;
    let agent = field(draft, "agent_type", "build", 128)?;
    let model = text(draft, "model_ref")?.filter(|s| !s.is_empty());
    if model.is_some_and(|s| s.len() > 1024 || s.chars().any(char::is_control)) {
        return Err(Error::Invalid);
    }
    let priority = match draft.get("priority") {
        None | Some(Value::Null) => 0,
        Some(Value::Number(n)) => n.as_str().parse::<i32>().map_err(|_| Error::Invalid)?,
        _ => return Err(Error::Invalid),
    };
    let mut metadata = match draft.get("metadata") {
        None | Some(Value::Null) => Object::new(),
        Some(Value::Object(m)) => m.clone(),
        _ => return Err(Error::Invalid),
    };
    // Ownership is inherited from the locked parent, never from the draft.
    metadata.remove("tenant_id");
    metadata.remove("user_id");
    metadata.remove("codebase_id");
    metadata.insert("workspace_id".into(), Value::String(workspace.into()));
    metadata.insert("agent_type".into(), Value::String(agent.into()));
    metadata.insert(
        "post_clone_parent_task_id".into(),
        Value::String(parent_id.into()),
    );
    if let Some(model) = model {
        metadata.insert("model_ref".into(), Value::String(model.into()));
    }
    let use_job = text(&metadata, "source")? == Some("forgejo-webhook")
        && job_scopes.iter().any(|scope| scope.tenant == worker.tenant
            && scope.workspace == workspace
            && text(&metadata, "repo").ok().flatten() == Some(scope.repository.as_str()));
    let timeout = if use_job { 7200_u64 } else { 604800_u64 };
    if use_job {
        let repo = text(&metadata, "repo")?.ok_or(Error::Invalid)?.to_owned();
        metadata = crate::task_jobs::route(&metadata, workspace, timeout,
            &std::collections::BTreeSet::from([repo])).map_err(|_| Error::Invalid)?;
    }
    let target = text(&metadata, "target_agent_name")?
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if target
        .as_ref()
        .is_some_and(|s| s.len() > 1024 || s.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    let caps=match metadata.get("required_capabilities") {
        None | Some(Value::Null)=>Value::Array(vec![]),
        Some(Value::Array(caps)) if caps.len()<=128 && caps.iter().all(|v| matches!(v,Value::String(s) if !s.is_empty() && s.len()<=255 && !s.chars().any(char::is_control)))=>Value::Array(caps.clone()),
        _=>return Err(Error::Invalid),
    };
    let metadata = json::encode(&Value::Object(metadata));
    if metadata.len() > 512 * 1024 {
        return Err(Error::Invalid);
    }
    let id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let run = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    one(c,"WITH created AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,priority,model,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7::integer,$8,$9::jsonb,'pending',$10::timestamptz,$10::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&id),Some(&worker.tenant),Some(workspace),Some(title),Some(prompt),Some(agent),Some(&priority.to_string()),model,Some(&metadata),Some(date)])?.ok_or(Error::Unavailable)?;
    one(c,"WITH created AS (INSERT INTO task_runs(id,task_id,tenant_id,status,dispatch_mode,task_timeout_seconds,priority,model_ref,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,'queued','fire_and_forget',$9::integer,$4::integer,$5,$6,$7::jsonb,$8::timestamptz,$8::timestamptz) RETURNING id) SELECT to_jsonb(created) FROM created",&[Some(&run),Some(&id),Some(&worker.tenant),Some(&priority.to_string()),model,target.as_deref(),Some(&json::encode(&caps)),Some(date),Some(&timeout.to_string())])?.ok_or(Error::Unavailable)?;
    one(c,"WITH admitted AS (INSERT INTO post_clone_admissions(tenant_id,parent_task_id,task_id,run_id,workspace_id,created_at) VALUES($1,$2,$3,$4,$5,$6::timestamptz) RETURNING task_id) SELECT to_jsonb(admitted) FROM admitted",&[Some(&worker.tenant),Some(parent_id),Some(&id),Some(&run),Some(workspace),Some(date)])?.ok_or(Error::Unavailable)?;
    Ok(Some(id))
}
fn field<'a>(draft: &'a Object, key: &str, default: &'a str, max: usize) -> Result<&'a str, Error> {
    let value = text(draft, key)?
        .filter(|s| !s.is_empty())
        .unwrap_or(default);
    if value.len() > max || value.contains('\0') {
        return Err(Error::Invalid);
    }
    Ok(value)
}
