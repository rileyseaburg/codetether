//! Pin a review target for each completed code/fix parent. This is selection,
//! not admission: the reviewer must still validate the exact head before work.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_workflow_journal as journal,
    usage::Config,
};
use crate::{
    forgejo::{
        client::Client,
        issue_plan::Plan,
        issue_pr::Prepared,
        publisher,
        pull_request::PullRequest,
        workflow::{Phase, Stage},
    },
    json::{self, Object, Value},
};
pub fn resolve(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<PullRequest, Error> {
    resolve_inner(config, b, key, target, None, &mut authorize)
}
fn resolve_inner(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    fresh: Option<Prepared>,
    mut authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<PullRequest, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let state = journal::advance_on(&mut c, b, key, None, &mut authorize)?.state;
    if state.phase() != &Phase::Dispatch(Stage::Review) {
        return Err(Error::Conflict);
    }
    let parent = state.parent_task();
    let task = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t JOIN task_runs r ON r.id=t.metadata->>'workflow_run_id' AND r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=$1 AND r.status='completed' FOR UPDATE OF t FOR SHARE OF r",
        &[Some(parent)],
    )?
    .ok_or(Error::Conflict)?;
    let Some(Value::Object(meta)) = task.get("metadata") else {
        return Err(Error::Conflict);
    };
    if text(&task, "tenant_id")? != Some(b.tenant)
        || text(&task, "workspace_id")? != Some(b.workspace)
        || text(&task, "status")? != Some("completed")
        || text(meta, "source")? != Some("forgejo-webhook")
        || text(meta, "repo")? != Some(b.repository)
        || text(meta, "native_workflow_receipt")? != Some(key)
        || meta.get("workflow_attempt") != Some(&u64::from(state.attempt()).into())
        || !matches!(text(meta, "workflow_stage")?, Some("code" | "fix"))
    {
        return Err(Error::Forbidden);
    }
    let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = Plan::from_object(&plan).map_err(|_| Error::Conflict)?;
    let creation=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_task_creation t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let gateway = target.address.to_string();
    if text(&creation, "gateway")? != Some(&gateway)
        || plan.clone_url != target.clone_url
        || plan.repository != b.repository
        || meta.get("forgejo_agent_task_id") != creation.get("remote_task_id")
        || text(meta, "branch_name")? != Some(&plan.work_branch)
    {
        return Err(Error::Conflict);
    }
    if super::forgejo_recovery_runtime::paused(b.repository, plan.number) {
        return Err(Error::Forbidden);
    }
    let saved = one(
        &mut c,
        "SELECT to_jsonb(t) FROM forgejo_workflow_review_targets t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",
        &[Some(b.tenant), Some(b.repository), Some(key), Some(parent)],
    )?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let pr = if let Some(saved) = saved {
        if text(&saved, "gateway")? != Some(&gateway) {
            return Err(Error::Conflict);
        }
        let Some(Value::Object(snapshot)) = saved.get("snapshot") else {
            return Err(Error::Conflict);
        };
        PullRequest::from_snapshot(snapshot.clone()).map_err(|_| Error::Conflict)?
    } else {
        let remote = match creation.get("remote_task_id") {
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?,
            _ => return Err(Error::Conflict),
        };
        let client = Client::new(target.address, target.token, b.repository, remote)
            .map_err(|_| Error::Invalid)?;
        c.query(
            "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
            &[Some(&format!(
                "forgejo-issue-pr:{}:{}:{}",
                b.tenant, b.repository, plan.number
            ))],
        )
        .map_err(|_| Error::Unavailable)?;
        let issue = plan.number.to_string();
        let publication = one(
            &mut c,
            "SELECT to_jsonb(p) FROM forgejo_issue_pr_publications p WHERE tenant_id=$1 AND repository=$2 AND issue_number=$3::bigint FOR UPDATE",
            &[Some(b.tenant), Some(b.repository), Some(&issue)],
        )?;
        let mut denied = None;
        let mut check = || {
            authorize(&workspace).map_err(|e| {
                denied = Some(e);
                publisher::Error::Unavailable
            })
        };
        let result = if plan.pull_request > 0 {
            client
                .bound_pull_request(plan.pull_request, &plan.work_branch, &mut check)
                .map(Some)
        } else {
            client.find_open_pull_request(&plan.work_branch, &mut check)
        };
        if let Some(error) = denied {
            return Err(error);
        }
        let found = result.map_err(remote_error)?;
        let pr = if let Some(pr) = found {
            if let Some(publication) = &publication
                && text(publication, "delivery_key")? == Some(key)
                && text(publication, "parent_task_id")? == Some(parent)
            {
                if text(publication, "gateway")? != Some(&gateway) {
                    return Err(Error::Conflict);
                }
                if publication
                    .get("pr_number")
                    .is_none_or(|v| v == &Value::Null)
                {
                    let Some(Value::Object(record)) = publication.get("prepared") else {
                        return Err(Error::Conflict);
                    };
                    let prepared = Prepared::from_record(record).map_err(|_| Error::Conflict)?;
                    if pr.head_sha != prepared.head || pr.branch != prepared.branch {
                        return Err(Error::Conflict);
                    }
                    let mut denied = None;
                    let result = client.confirm_issue_pr(pr.number, &prepared, || {
                        authorize(&workspace).map_err(|error| {
                            denied = Some(error);
                            publisher::Error::Unavailable
                        })
                    });
                    if let Some(error) = denied {
                        return Err(error);
                    }
                    result.map_err(remote_error)?;
                    c.query("UPDATE forgejo_issue_pr_publications SET pr_number=$4::bigint,confirmed_at=NOW() WHERE tenant_id=$1 AND repository=$2 AND issue_number=$3::bigint",&[Some(b.tenant),Some(b.repository),Some(&issue),Some(&pr.number.to_string())]).map_err(|_|Error::Unavailable)?;
                }
            }
            pr
        } else {
            if plan.pull_request != 0 || text(meta, "workflow_stage")? != Some("code") {
                return Err(Error::Conflict);
            }
            let mut denied = None;
            let mut check = || {
                authorize(&workspace).map_err(|error| {
                    denied = Some(error);
                    publisher::Error::Unavailable
                })
            };
            if let Some(publication) = publication {
                if text(&publication, "gateway")? != Some(&gateway)
                    || text(&publication, "delivery_key")? != Some(key)
                    || text(&publication, "parent_task_id")? != Some(parent)
                {
                    return Err(Error::Conflict);
                }
                let Some(Value::Object(record)) = publication.get("prepared") else {
                    return Err(Error::Conflict);
                };
                let prepared = Prepared::from_record(record).map_err(|_| Error::Conflict)?;
                if fresh.as_ref() != Some(&prepared)
                    || publication
                        .get("pr_number")
                        .is_some_and(|v| v != &Value::Null)
                {
                    return Err(Error::OutcomeUnknown);
                }
                let result = client.create_issue_pr(&prepared, &mut check);
                if let Some(error) = denied {
                    return Err(error);
                }
                let pr = result.map_err(remote_error)?;
                c.query("UPDATE forgejo_issue_pr_publications SET pr_number=$4::bigint,confirmed_at=NOW() WHERE tenant_id=$1 AND repository=$2 AND issue_number=$3::bigint",&[Some(b.tenant),Some(b.repository),Some(&issue),Some(&pr.number.to_string())]).map_err(|_|Error::OutcomeUnknown)?;
                pr
            } else {
                let result = client.prepare_issue_pr(plan.number, &mut check);
                if let Some(error) = denied {
                    return Err(error);
                }
                let prepared = result.map_err(remote_error)?;
                if prepared.branch != plan.work_branch {
                    return Err(Error::Conflict);
                }
                c.query("INSERT INTO forgejo_issue_pr_publications(tenant_id,repository,issue_number,delivery_key,parent_task_id,gateway,prepared) VALUES($1,$2,$3::bigint,$4,$5,$6,$7::jsonb)",&[Some(b.tenant),Some(b.repository),Some(&issue),Some(key),Some(parent),Some(&gateway),Some(&json::encode(&Value::Object(prepared.record())))]).map_err(|_|Error::Unavailable)?;
                authorize(&workspace)?;
                command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
                return resolve_inner(config, b, key, target, Some(prepared), authorize);
            }
        };
        if text(meta, "workflow_stage")? == Some("fix")
            && text(meta, "pr_head_sha")?
                .is_some_and(|head| head.eq_ignore_ascii_case(&pr.head_sha))
        {
            return Err(Error::Conflict);
        }
        c.query("INSERT INTO forgejo_workflow_review_targets(tenant_id,repository,delivery_key,parent_task_id,gateway,snapshot) VALUES($1,$2,$3,$4,$5,$6::jsonb)",&[Some(b.tenant),Some(b.repository),Some(key),Some(parent),Some(&gateway),Some(&json::encode(&Value::Object(pr.snapshot())))]).map_err(|_|Error::Unavailable)?;
        pr
    };
    if !pr.open
        || pr.branch != plan.work_branch
        || (plan.pull_request > 0 && pr.number != plan.pull_request)
    {
        return Err(Error::Conflict);
    }
    // Expose the confirmed output PR to the recovery/merge writer discovery
    // contract. Keep the task's input head and any later publication flags intact.
    match meta.get("forgejo_published_pr") {
        None | Some(Value::Null) => {
            c.query("UPDATE tasks SET metadata=metadata || jsonb_build_object('forgejo_published_pr',jsonb_build_object('number',$3::bigint,'url',$4::text)) WHERE id=$1 AND tenant_id=$2",
                &[Some(parent), Some(b.tenant), Some(&pr.number.to_string()), Some(&pr.url)])
                .map_err(|_| Error::Unavailable)?;
        }
        Some(Value::Object(publication))
            if publication.get("number") == Some(&pr.number.into()) => {}
        _ => return Err(Error::Conflict),
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(pr)
}

fn remote_error(error: publisher::Error) -> Error {
    match error {
        publisher::Error::Invalid => Error::Conflict,
        publisher::Error::Unavailable => Error::Unavailable,
        publisher::Error::OutcomeUnknown => Error::OutcomeUnknown,
    }
}
