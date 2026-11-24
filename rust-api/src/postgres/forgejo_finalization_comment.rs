//! Completion-comment delivery and the final workflow transition share a
//! durable receipt. Uncertain submissions are only reconciled, never repeated.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_finalization_status as status,
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_prepare_observation::Observed,
    forgejo_workflow_journal::Delivery,
    usage::Config,
};
use crate::forgejo::{
    client::Client,
    comments::WorkflowComment,
    issue_plan::Plan,
    publisher,
    workflow::{Event, Phase},
};
pub fn deliver(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    authorize: impl FnMut(&crate::json::Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    deliver_source(config, b, key, target, false, authorize)
}
pub fn deliver_remediation(
    config: &Config,
    b: &Binding<'_>,
    head: &str,
    target: &super::forgejo_remediation_creation::Target<'_>,
    authorize: impl FnMut(&crate::json::Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let destination = Target {
        address: target.address,
        token: target.token,
        clone_url: "",
    };
    deliver_source(config, b, head, &destination, true, authorize)
}
fn deliver_source(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    remediation: bool,
    mut authorize: impl FnMut(&crate::json::Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let snapshot = status::advance_source(&mut c, b, key, remediation, None, &mut authorize)?;
    if !matches!(snapshot.state.phase(), Phase::Finalize { .. }) {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed {
            snapshot,
            advanced: false,
        });
    }
    let (projection, _) =
        status::checked_source(&mut c, b, key, target, remediation, &mut authorize)?;
    let args = [
        Some(b.tenant),
        Some(b.repository),
        Some(key),
        Some(projection.attempt.as_str()),
    ];
    let confirmed=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_finalization_status t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint AND confirmed_at IS NOT NULL FOR SHARE",&args)?.ok_or(Error::Conflict)?;
    let status_name = match projection.status {
        crate::forgejo::workflow::Status::Completed => "completed",
        crate::forgejo::workflow::Status::Failed => "failed",
        crate::forgejo::workflow::Status::Cancelled => "cancelled",
    };
    if text(&confirmed, "gateway")? != Some(target.address.to_string().as_str())
        || text(&confirmed, "active_task_id")? != Some(projection.task.as_str())
        || text(&confirmed, "status")? != Some(status_name)
        || confirmed.get("remote_task_id") != Some(&projection.remote.into())
    {
        return Err(Error::Conflict);
    }
    let issue_number = if remediation {
        let fields=one(&mut c,"SELECT request FROM forgejo_remediation_inbox WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3",&args[..3])?.ok_or(Error::Conflict)?;
        crate::forgejo::remediation::Request::parse(fields)
            .map_err(|_| Error::Conflict)?
            .pull_request()
    } else {
        let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&args[..3])?.ok_or(Error::Conflict)?;
        Plan::from_object(&plan)
            .map_err(|_| Error::Conflict)?
            .number
    };
    let existing = one(
        &mut c,
        "SELECT to_jsonb(t) FROM forgejo_finalization_comments t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint FOR UPDATE",
        &args,
    )?;
    let fresh = existing.is_none();
    let comment = if let Some(row) = existing {
        if row.get("issue_number") != Some(&issue_number.into()) {
            return Err(Error::Conflict);
        }
        WorkflowComment::from_recorded(
            projection.remote,
            snapshot.state.attempt(),
            text(&row, "body")?.ok_or(Error::Conflict)?,
        )
        .map_err(|_| Error::Conflict)?
    } else {
        let comment =
            WorkflowComment::new(projection.remote, &snapshot.state).map_err(|_| Error::Invalid)?;
        c.query("INSERT INTO forgejo_finalization_comments(tenant_id,repository,delivery_key,attempt,issue_number,body) VALUES($1,$2,$3,$4::bigint,$5::bigint,$6)",&[args[0],args[1],args[2],args[3],Some(&issue_number.to_string()),Some(comment.body())]).map_err(|_|Error::Unavailable)?;
        comment
    };
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let (current, workspace) =
        status::checked_source(&mut c, b, key, target, remediation, &mut authorize)?;
    if current != projection {
        return Err(Error::Conflict);
    }
    let snapshot = status::advance_source(&mut c, b, key, remediation, None, &mut authorize)?;
    let row=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_finalization_comments t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint FOR UPDATE",&args)?.ok_or(Error::Conflict)?;
    if text(&row, "body")? != Some(comment.body())
        || row.get("issue_number") != Some(&issue_number.into())
    {
        return Err(Error::Conflict);
    }
    let client = Client::new(
        target.address,
        target.token,
        b.repository,
        projection.remote,
    )
    .map_err(|_| Error::Invalid)?;
    let mut denied = None;
    let mut check = || {
        authorize(&workspace).map_err(|e| {
            denied = Some(e);
            publisher::Error::Unavailable
        })
    };
    let result = client
        .find_workflow_comment(issue_number, &comment, &mut check)
        .and_then(|found| match found {
            Some(id) => Ok(id),
            None if fresh => client.create_workflow_comment(issue_number, &comment, &mut check),
            None => Err(publisher::Error::OutcomeUnknown),
        });
    if let Some(error) = denied {
        return Err(error);
    }
    let id = result.map_err(|e| match e {
        publisher::Error::Invalid => Error::Invalid,
        publisher::Error::Unavailable => Error::Unavailable,
        publisher::Error::OutcomeUnknown => Error::OutcomeUnknown,
    })?;
    if id == 0 || id > i64::MAX as u64 {
        return Err(Error::OutcomeUnknown);
    }
    authorize(&workspace)?;
    c.query("UPDATE forgejo_finalization_comments SET comment_id=$5::bigint,confirmed_at=NOW() WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint",&[args[0],args[1],args[2],args[3],Some(&id.to_string())]).map_err(|_|Error::OutcomeUnknown)?;
    let snapshot = status::advance_source(
        &mut c,
        b,
        key,
        remediation,
        Some(Delivery {
            id: &format!("finalized:{}", projection.attempt),
            expected_revision: snapshot.revision,
            event: &Event::Finalized,
        }),
        &mut authorize,
    )?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed {
        snapshot,
        advanced: true,
    })
}
