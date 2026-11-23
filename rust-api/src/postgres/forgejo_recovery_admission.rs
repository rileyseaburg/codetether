//! Recovery task/run admission under the native issue and tenant locks.
//! Notification and worker dispatch are deliberately post-commit operations.
use super::{
    Session,
    execution_claim::{Error, one, text},
    forgejo_execution_ownership as ownership,
    forgejo_recovery_context::{self as context, State},
    forgejo_review_admission::Admitted,
    forgejo_review_snapshot::{self as snapshot, Scope},
    usage::Config,
};
use crate::{
    execution::AgentTask,
    forgejo::{recovery_plan, recovery_writer::ObservedWriter},
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub struct Options<'a> {
    pub user: &'a str,
    pub model: &'a str,
    pub api_base: &'a str,
}
pub enum Subject<'a> {
    Control,
    Task(&'a Object),
    Workspace(&'a Object),
}
pub enum Outcome {
    Skipped,
    Waiting,
    NeedsInput {
        blocker: String,
        domain: &'static str,
    },
    Admitted(Admitted),
}
pub fn admit(
    config: &Config,
    scope: &Scope<'_>,
    options: &Options<'_>,
    writer: &ObservedWriter,
    now: &Timestamp,
    authorize: impl FnMut(Subject<'_>) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    if options.user.is_empty()
        || options.model.is_empty()
        || options.model.len() > 255
        || options.model.chars().any(char::is_control)
        || writer.repository() != scope.repository
        || writer.pull_request().number != scope.number
        || !writer
            .pull_request()
            .head_sha
            .eq_ignore_ascii_case(scope.head)
    {
        return Err(Error::Invalid);
    }
    let auth = std::cell::RefCell::new(authorize);
    ownership::run(
        config,
        &ownership::Scope {
            repository: scope.repository,
            issue: writer.issue(),
            native_task: writer.native_task(),
            api_base: options.api_base,
            attempt: 2,
        },
        || (auth.borrow_mut())(Subject::Control),
        |c| {
            admit_locked(c, scope, options, writer, now, &mut |s| {
                (auth.borrow_mut())(s)
            })
        },
    )
}
fn admit_locked(
    c: &mut Session,
    scope: &Scope<'_>,
    options: &Options<'_>,
    writer: &ObservedWriter,
    now: &Timestamp,
    auth: &mut impl FnMut(Subject<'_>) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    one(
        c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    one(
        c,
        "SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(options.user), Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let state = context::load(c, scope, |task| auth(Subject::Task(task)))?;
    let (owner, source, draft) = match state {
        State::Skip => return Ok(Outcome::Skipped),
        State::Waiting => return Ok(Outcome::Waiting),
        State::NeedsInput { blocker, domain } => {
            return diagnostic(c, scope, blocker, domain, auth);
        }
        State::Existing(id) => return replay(c, scope, options, writer, now, &id, auth),
        State::Ready {
            owner,
            source,
            history,
            blocked_evidence,
        } => {
            let draft = match writer.prepare(&owner, &source, &history, blocked_evidence) {
                Ok(d) => d,
                Err(recovery_plan::Error::Blocked(reason)) => {
                    return diagnostic(c, scope, reason.into(), "writer_authorization", auth);
                }
                Err(recovery_plan::Error::NotReady) => return Ok(Outcome::Waiting),
                Err(recovery_plan::Error::Invalid) => return Err(Error::Invalid),
            };
            (owner, source, draft)
        }
    };
    let workspace = workspace(c, scope.tenant, &draft.workspace)?;
    auth(Subject::Workspace(&workspace))?;
    super::knative_cleanup::check_new_work(c, scope.tenant, &draft.workspace)?;
    let budget = one(
        c,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(scope.tenant), Some(&now.isoformat())],
    )?
    .ok_or(Error::Forbidden)?;
    if budget.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    let quota = one(
        c,
        "SELECT jsonb_build_object('allowed',allowed) FROM check_user_task_limits($1)",
        &[Some(options.user)],
    )?
    .ok_or(Error::Forbidden)?;
    if quota.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    if let Some(worker) = text(&draft.metadata, "target_worker_id")? {
        one(c,"SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 AND capabilities ? 'persistent-workspace' FOR SHARE",
            &[Some(worker),Some(scope.tenant)])?.ok_or(Error::Forbidden)?;
    }
    let mut request = request(options, writer);
    request.insert("metadata".into(), Value::Object(draft.metadata.clone()));
    request.insert("workspace".into(), Value::String(draft.workspace.clone()));
    request.insert("prompt".into(), Value::String(draft.prompt.clone()));
    request.insert("title".into(), Value::String(draft.title.clone()));
    let task_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let run_id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let date = now.isoformat();
    // The history check includes legacy tasks. A journal collision is still a
    // conflict, never a reason to silently invent a second recovery.
    if one(c,"SELECT jsonb_build_object('id',task_id) FROM forgejo_review_admissions WHERE tenant_id=$1 AND work_key=$2",
        &[Some(scope.tenant),Some(&draft.work_key)])?.is_some() {return Err(Error::Conflict)}
    let task=one(c,"WITH t AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,model,priority,metadata,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,'build',$6,5,$7::jsonb,'pending',$8::timestamptz,$8::timestamptz) RETURNING *) SELECT to_jsonb(t) FROM t",
        &[Some(&task_id),Some(scope.tenant),Some(&draft.workspace),Some(&draft.title),Some(&draft.prompt),Some(options.model),Some(&json::encode(&Value::Object(draft.metadata.clone()))),Some(&date)])?.ok_or(Error::Unavailable)?;
    c.query("INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,priority,model_ref,task_timeout_seconds,target_agent_name,required_capabilities,created_at,updated_at) VALUES($1,$2,$3,$4,'queued',5,$5,3600,$6,'[\"persistent-workspace\"]'::jsonb,$7::timestamptz,$7::timestamptz)",
        &[Some(&run_id),Some(&task_id),Some(scope.tenant),Some(options.user),Some(options.model),text(&draft.metadata,"target_agent_name")?,Some(&date)]).map_err(|_|Error::Unavailable)?;
    c.query("INSERT INTO forgejo_review_admissions(tenant_id,work_key,parent_task_id,task_id,run_id,request) VALUES($1,$2,$3,$4,$5,$6::jsonb)",
        &[Some(scope.tenant),Some(&draft.work_key),Some(scope.owner),Some(&task_id),Some(&run_id),Some(&json::encode(&Value::Object(request)))]).map_err(|_|Error::Unavailable)?;
    c.query("UPDATE tasks SET metadata=metadata || jsonb_build_object('recovery_task_id',$3::text,'recovery_state','dispatched','recovery_blocker',NULL,'recovery_reconciled',false),updated_at=NOW() WHERE tenant_id=$1 AND id=$2",
        &[Some(scope.tenant),Some(scope.owner),Some(&task_id)]).map_err(|_|Error::Unavailable)?;
    auth(Subject::Task(&owner))?;
    auth(Subject::Task(&source))?;
    auth(Subject::Task(&task))?;
    auth(Subject::Workspace(&workspace))?;
    Ok(Outcome::Admitted(Admitted {
        task: AgentTask::from_row(&task, now).map_err(|_| Error::Unavailable)?,
        run_id,
        created: true,
    }))
}
fn workspace(c: &mut Session, tenant: &str, id: &str) -> Result<Object, Error> {
    one(
        c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(id), Some(tenant)],
    )?
    .ok_or(Error::Forbidden)
}
fn request(options: &Options<'_>, writer: &ObservedWriter) -> Object {
    Object::from([
        ("model".into(), Value::String(options.model.into())),
        ("user".into(), Value::String(options.user.into())),
        ("native_task".into(), writer.native_task().into()),
        ("issue".into(), writer.issue().into()),
        (
            "head".into(),
            Value::String(writer.pull_request().head_sha.clone()),
        ),
        (
            "repository".into(),
            Value::String(writer.repository().into()),
        ),
        (
            "api_base".into(),
            Value::String(options.api_base.trim_end_matches('/').into()),
        ),
    ])
}
fn replay(
    c: &mut Session,
    scope: &Scope<'_>,
    options: &Options<'_>,
    writer: &ObservedWriter,
    now: &Timestamp,
    id: &str,
    auth: &mut impl FnMut(Subject<'_>) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    let journal=one(c,"SELECT to_jsonb(a) FROM forgejo_review_admissions a WHERE tenant_id=$1 AND parent_task_id=$2 AND task_id=$3",
        &[Some(scope.tenant),Some(scope.owner),Some(id)])?.ok_or(Error::Conflict)?;
    let Some(Value::Object(original)) = journal.get("request") else {
        return Err(Error::Conflict);
    };
    if request(options, writer)
        .iter()
        .any(|(k, v)| original.get(k) != Some(v))
    {
        return Err(Error::Conflict);
    }
    let task = one(
        c,
        "SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(scope.tenant), Some(id)],
    )?
    .ok_or(Error::Conflict)?;
    for (saved, live) in [
        ("workspace", "workspace_id"),
        ("prompt", "prompt"),
        ("title", "title"),
        ("model", "model"),
    ] {
        if original.get(saved) != task.get(live) {
            return Err(Error::Conflict);
        }
    }
    let (Some(Value::Object(saved)), Some(Value::Object(live))) =
        (original.get("metadata"), task.get("metadata"))
    else {
        return Err(Error::Conflict);
    };
    if saved.iter().any(|(k, v)| live.get(k) != Some(v)) {
        return Err(Error::Conflict);
    }
    let workspace = workspace(
        c,
        scope.tenant,
        text(&task, "workspace_id")?.ok_or(Error::Conflict)?,
    )?;
    auth(Subject::Task(&task))?;
    auth(Subject::Workspace(&workspace))?;
    let run_id = text(&journal, "run_id")?.ok_or(Error::Conflict)?.to_owned();
    one(c,"SELECT jsonb_build_object('id',id) FROM task_runs WHERE tenant_id=$1 AND task_id=$2 AND id=$3",
        &[Some(scope.tenant),Some(id),Some(&run_id)])?.ok_or(Error::Conflict)?;
    Ok(Outcome::Admitted(Admitted {
        task: AgentTask::from_row(&task, now).map_err(|_| Error::Unavailable)?,
        run_id,
        created: false,
    }))
}
fn diagnostic(
    c: &mut Session,
    scope: &Scope<'_>,
    blocker: String,
    domain: &'static str,
    auth: &mut impl FnMut(Subject<'_>) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    c.query("UPDATE tasks SET metadata=metadata || jsonb_build_object('recovery_state','needs_input','recovery_blocker',$3::text,'recovery_domain',$4::text),updated_at=NOW() WHERE tenant_id=$1 AND id=$2",
        &[Some(scope.tenant),Some(scope.owner),Some(&blocker),Some(domain)]).map_err(|_|Error::Unavailable)?;
    auth(Subject::Task(&snapshot::owner(c, scope)?))?;
    Ok(Outcome::NeedsInput { blocker, domain })
}
