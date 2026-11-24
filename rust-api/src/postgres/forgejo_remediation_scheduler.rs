//! Bounded traversal of durable remediation requests through the native lifecycle.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_issue_inbox::Binding,
    forgejo_remediation_creation::{self as creation, Target},
    forgejo_workflow_journal as journal,
    usage::Config,
};
use crate::{
    forgejo::{
        remediation::Request,
        workflow::{Phase, Stage},
    },
    json::{Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, Default)]
pub struct Report {
    pub next: Option<String>,
    pub created: u64,
    pub admitted: u64,
    pub advanced: u64,
    pub deferred: Vec<(String, Error)>,
}
pub fn tick(
    config: &Config,
    b: &Binding<'_>,
    target: &Target<'_>,
    after: Option<&str>,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Report, Error> {
    if after
        .is_some_and(|s| !matches!(s.len(), 40 | 64) || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(b.tenant), Some(b.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let mut candidates = rows(
        &mut c,
        "SELECT jsonb_build_object('head',i.head_sha,'request',i.request,'created',c.remote_task_id IS NOT NULL) FROM forgejo_remediation_inbox i LEFT JOIN forgejo_remediation_creation c USING(tenant_id,repository,head_sha) WHERE i.tenant_id=$1 AND i.repository=$2 AND i.workspace_id=$3 AND i.worker=$4 AND i.model=$5 AND ($6::text IS NULL OR i.head_sha>$6) ORDER BY i.head_sha LIMIT 33",
        &[
            Some(b.tenant),
            Some(b.repository),
            Some(b.workspace),
            Some(b.worker),
            Some(b.model),
            after,
        ],
    )?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    drop(c);
    let more = candidates.len() > 32;
    candidates.truncate(32);
    let mut report = Report::default();
    if more {
        report.next = candidates
            .last()
            .map(|r| text(r, "head").and_then(|s| s.map(str::to_owned).ok_or(Error::Invalid)))
            .transpose()?;
    }
    for row in candidates {
        let head = text(&row, "head")?.ok_or(Error::Invalid)?;
        let result = (|| {
            let Some(Value::Object(fields)) = row.get("request") else {
                return Err(Error::Invalid);
            };
            let request = Request::parse(fields.clone()).map_err(|_| Error::Invalid)?;
            if request.head() != head {
                return Err(Error::Conflict);
            }
            if row.get("created") != Some(&Value::Bool(true)) {
                creation::deliver(config, b, &request, target, &mut authorize)?;
                report.created += 1;
                return Ok(());
            }
            let snapshot = journal::advance_remediation(config, b, head, None, &mut authorize)?;
            let observed = match snapshot.state.phase() {
                Phase::Dispatch(Stage::Remediate) => {
                    let result = super::forgejo_remediation_admission::admit(
                        config,
                        b,
                        &request,
                        target,
                        now,
                        &mut authorize,
                    )?;
                    report.admitted += u64::from(result.created);
                    return Ok(());
                }
                Phase::Wait(Stage::Remediate) => {
                    let observed = super::forgejo_prepare_observation::observe_remediation(
                        config,
                        b,
                        head,
                        &mut authorize,
                    )?;
                    if observed.advanced {
                        observed
                    } else {
                        super::forgejo_workflow_timer::expire_remediation_stage(
                            config,
                            b,
                            head,
                            &mut authorize,
                        )?
                    }
                }
                Phase::Cancel {
                    stage: Stage::Remediate,
                    ..
                } => super::forgejo_prepare_observation::cancel_pending(
                    config,
                    b,
                    head,
                    Stage::Remediate,
                    now,
                    &mut authorize,
                )?,
                Phase::Finalize { .. } => {
                    super::forgejo_finalization_status::deliver_remediation(
                        config,
                        b,
                        head,
                        target,
                        &mut authorize,
                    )?;
                    super::forgejo_finalization_comment::deliver_remediation(
                        config,
                        b,
                        head,
                        target,
                        &mut authorize,
                    )?
                }
                Phase::AwaitRetry => super::forgejo_workflow_timer::expire_remediation_retry(
                    config,
                    b,
                    head,
                    &mut authorize,
                )?,
                Phase::Done => return Ok(()),
                _ => return Err(Error::Conflict),
            };
            report.advanced += u64::from(observed.advanced);
            Ok(())
        })();
        if let Err(error) = result {
            report.deferred.push((head.into(), error));
        }
    }
    Ok(report)
}
