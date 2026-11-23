//! Serialize Ralph recovery and dispatch in the same transaction as child tasks.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_create::{Created, create_in_transaction},
    ralph_execution, ralph_runs,
    usage::Config,
};
use crate::{
    conversations::access::WorkspaceBinding,
    dispatch::{self, Job},
    execution::store::Publisher,
    ids::Uuid,
    json::{self, Object, Value},
    routing,
    timestamp::Timestamp,
};
use std::collections::BTreeMap;
pub struct Request<'a> {
    pub workspace: &'a WorkspaceBinding,
    pub run_id: &'a str,
    pub now: &'a Timestamp,
}
pub struct Report<E> {
    pub run: Object,
    pub created: Vec<Created<E>>,
}
/// The caller must reverify its credential and Ralph/task-write permissions in
/// authorize(). Both checks occur while the authoritative workspace/run is held.
/// Failed/unknown commits never publish. A later tick reconciles durable IDs.
pub fn tick<P: Publisher>(
    config: &Config,
    routing: &routing::Config,
    request: Request<'_>,
    publisher: &P,
    authorize: impl Fn() -> Result<(), Error>,
) -> Result<Report<P::Error>, Error> {
    let Request {
        workspace,
        run_id,
        now,
    } = request;
    if !workspace.may_write() {
        return Err(Error::Forbidden);
    }
    if run_id.is_empty() || run_id.len() > 1024 || run_id.contains('\0') {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",&[Some(workspace.id()),Some(workspace.tenant_id()),Some(workspace.path())])?.ok_or(Error::Forbidden)?;
    authorize()?;
    let raw=one(&mut c,"SELECT CASE WHEN octet_length(to_jsonb(r)::text)>900000 THEN jsonb_build_object('oversized',true) ELSE to_jsonb(r) END FROM ralph_runs r WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 FOR UPDATE",&[Some(run_id),Some(workspace.tenant_id()),Some(workspace.id())])?;
    let Some(raw)=raw else {
        // A selected candidate can be deleted before its turn. Skip that stale
        // candidate without treating it as revoked workspace authorization.
        let exists=one(&mut c,"SELECT jsonb_build_object('exists',true) FROM ralph_runs WHERE id=$1",&[Some(run_id)])?.is_some();
        return Err(if exists {Error::Forbidden} else {Error::Conflict});
    };
    let run = ralph_runs::project(&raw, now).ok_or(Error::Invalid)?;
    let Some(Value::Array(results)) = run.get("story_results") else {
        return Err(Error::Invalid);
    };
    let mut task_rows = BTreeMap::new();
    if matches!(text(&run, "status")?, Some("pending" | "running")) {
        for value in results {
            let Value::Object(result) = value else {
                return Err(Error::Invalid);
            };
            if text(result, "status")? != Some("running") {
                continue;
            }
            let task = text(result, "task_id")?.ok_or(Error::Conflict)?;
            let story = text(result, "story_id")?.ok_or(Error::Invalid)?;
            let row=one(&mut c,"SELECT CASE WHEN octet_length(COALESCE(result,''))+octet_length(COALESCE(error,''))>500000 THEN jsonb_build_object('oversized',true) ELSE jsonb_build_object('status',status,'result',result,'error',error) END FROM tasks WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 AND metadata->>'ralph_run_id'=$4 AND metadata->>'story_id'=$5 FOR SHARE",&[Some(task),Some(workspace.tenant_id()),Some(workspace.id()),Some(run_id),Some(story)])?.ok_or(Error::Forbidden)?;
            task_rows.insert(task.to_owned(), row);
        }
    }
    let mut transition = ralph_execution::advance(&run, &task_rows, now).map_err(|e| match e {
        ralph_execution::Error::MissingTask => Error::Unavailable,
        ralph_execution::Error::UnboundAttempt => Error::Conflict,
        _ => Error::Invalid,
    })?;
    let Some(Value::Array(mut results)) = transition.run.remove("story_results") else {
        return Err(Error::Invalid);
    };
    let mut created = Vec::new();
    for planned in transition.tasks {
        let id = Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated();
        let template = Value::Object(planned.template);
        let prepared = dispatch::prepare(
            routing,
            Job {
                id: run_id,
                run_id: &id,
                name: "Ralph story",
                template: &template,
                tenant_id: Some(workspace.tenant_id()),
                user_id: None,
                trigger_mode: "ralph",
            },
        )
        .map_err(|_| Error::Invalid)?;
        let task = create_in_transaction(&mut c, workspace, &prepared, &id, now)?;
        let Some(Value::Object(mut result)) = results.get(planned.result_index).cloned() else {
            return Err(Error::Invalid);
        };
        result.insert("task_id".into(), Value::String(id));
        results[planned.result_index] = Value::Object(result);
        created.push(task);
    }
    transition
        .run
        .insert("story_results".into(), Value::Array(results));
    let encoded = json::encode(&Value::Object(transition.run.clone()));
    if encoded.len() > 900000 {
        return Err(Error::Invalid);
    }
    if transition.run != run {
        one(&mut c,"WITH changed AS (UPDATE ralph_runs SET status=$2::jsonb->>'status',current_iteration=($2::jsonb->>'current_iteration')::integer,started_at=($2::jsonb->>'started_at')::timestamptz,completed_at=($2::jsonb->>'completed_at')::timestamptz,story_results=$2::jsonb->'story_results',logs=$2::jsonb->'logs' WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(run_id),Some(&encoded)])?.ok_or(Error::Conflict)?;
    }
    authorize()?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    drop(c);
    Ok(Report {
        run: transition.run,
        created: created
            .into_iter()
            .map(|task| Created {
                publication: publisher.publish(&task),
                task,
            })
            .collect(),
    })
}
