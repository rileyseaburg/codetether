//! Bounded, fair traversal of confirmed issue workflows.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_issue_inbox::Binding,
    forgejo_workflow_journal as journal,
    usage::Config,
};
use crate::{
    forgejo::workflow::{Phase, Stage},
    json::Object,
    timestamp::Timestamp,
};
#[derive(Debug, Default)]
pub struct Report {
    pub next: Option<String>,
    pub prepared: u64,
    pub coded: u64,
    pub advanced: u64,
    pub deferred: Vec<(String, Error)>,
}
/// Each call scans at most 32 receipts. Continue at `next`, then wrap to None.
/// Discovery grants no authority: every action revalidates the current binding.
pub fn tick(
    config: &Config,
    b: &Binding<'_>,
    target: &super::forgejo_issue_plans::Target<'_>,
    after: Option<&str>,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Report, Error> {
    if after.is_some_and(|s| s.len() > 2048 || s.contains('\0')) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let mut candidates = rows(
        &mut c,
        "SELECT jsonb_build_object('key',i.delivery_key) FROM forgejo_issue_inbox i JOIN forgejo_task_creation t USING(tenant_id,repository,delivery_key) WHERE i.tenant_id=$1 AND i.repository=$2 AND i.workspace_id=$3 AND i.worker=$4 AND i.model=$5 AND t.remote_task_id IS NOT NULL AND ($6::text IS NULL OR i.delivery_key>$6) ORDER BY i.delivery_key LIMIT 33",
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
            .map(|r| text(r, "key").and_then(|s| s.map(str::to_owned).ok_or(Error::Unavailable)))
            .transpose()?;
    }
    for row in candidates {
        let key = text(&row, "key")?.ok_or(Error::Unavailable)?;
        let result = (|| {
            let current = journal::advance(config, b, key, None, &mut authorize)?;
            match current.state.phase() {
                Phase::Dispatch(Stage::Prepare) => {
                    let result = super::forgejo_prepare_admission::admit(
                        config,
                        b,
                        key,
                        now,
                        &mut authorize,
                    )?;
                    report.prepared += u64::from(result.created);
                }
                Phase::Wait(Stage::Prepare) => {
                    let result = super::forgejo_prepare_observation::observe(
                        config,
                        b,
                        key,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(result.advanced);
                    if !result.advanced {
                        let expired = super::forgejo_workflow_timer::expire_stage(
                            config,
                            b,
                            key,
                            &mut authorize,
                        )?;
                        report.advanced += u64::from(expired.advanced);
                    }
                }
                Phase::Dispatch(Stage::Code) => {
                    super::forgejo_triage_context::freeze(config, b, key, target, &mut authorize)?;
                    let result = super::forgejo_prepare_admission::admit_code(
                        config,
                        b,
                        key,
                        now,
                        &mut authorize,
                    )?;
                    report.coded += u64::from(result.created);
                }
                Phase::Dispatch(Stage::Fix) => {
                    let admitted = super::forgejo_workflow_review_admission::admit_fix(
                        config,
                        b,
                        key,
                        target,
                        now,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(admitted.created);
                }
                Phase::Dispatch(Stage::Review) => {
                    super::forgejo_workflow_review_target::resolve(
                        config,
                        b,
                        key,
                        target,
                        &mut authorize,
                    )?;
                    let admitted = super::forgejo_workflow_review_admission::admit(
                        config,
                        b,
                        key,
                        target,
                        now,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(admitted.created);
                }
                Phase::Wait(Stage::Code) => {
                    let result = super::forgejo_prepare_observation::observe_code(
                        config,
                        b,
                        key,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(result.advanced);
                    if !result.advanced {
                        let expired = super::forgejo_workflow_timer::expire_stage(
                            config,
                            b,
                            key,
                            &mut authorize,
                        )?;
                        report.advanced += u64::from(expired.advanced);
                    }
                }
                Phase::Wait(Stage::Fix) => {
                    let result = super::forgejo_prepare_observation::observe_fix(
                        config,
                        b,
                        key,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(result.advanced);
                    if !result.advanced {
                        let expired = super::forgejo_workflow_timer::expire_stage(
                            config,
                            b,
                            key,
                            &mut authorize,
                        )?;
                        report.advanced += u64::from(expired.advanced);
                    }
                }
                Phase::Wait(Stage::Review) => {
                    let result = super::forgejo_prepare_observation::observe_review(
                        config,
                        b,
                        key,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(result.advanced);
                    if !result.advanced {
                        let expired = super::forgejo_workflow_timer::expire_stage(
                            config,
                            b,
                            key,
                            &mut authorize,
                        )?;
                        report.advanced += u64::from(expired.advanced);
                    }
                }
                Phase::Cancel {
                    stage: stage @ (Stage::Prepare | Stage::Code | Stage::Review | Stage::Fix),
                    ..
                } => {
                    let result = super::forgejo_prepare_observation::cancel_pending(
                        config,
                        b,
                        key,
                        *stage,
                        now,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(result.advanced);
                }
                Phase::Triage => {
                    let result = super::forgejo_triage_execution::resolve(
                        config,
                        b,
                        key,
                        target,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(result.advanced);
                    if result.closure.is_some() {
                        super::forgejo_triage_comment::deliver(
                            config,
                            b,
                            key,
                            target,
                            &mut authorize,
                        )?;
                        let closed = super::forgejo_triage_close::deliver(
                            config,
                            b,
                            key,
                            target,
                            &mut authorize,
                        )?;
                        report.advanced += u64::from(closed.advanced);
                    }
                }
                Phase::Finalize { .. } => {
                    super::forgejo_finalization_status::deliver(
                        config,
                        b,
                        key,
                        target,
                        &mut authorize,
                    )?;
                    let result = super::forgejo_finalization_comment::deliver(
                        config,
                        b,
                        key,
                        target,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(result.advanced);
                }
                Phase::PublishReview {
                    recovery_owner: false,
                } => {
                    let result = super::forgejo_workflow_review_publication::publish(
                        config,
                        b,
                        key,
                        target,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(result.advanced);
                }
                Phase::AwaitRetry => {
                    let result = super::forgejo_workflow_timer::expire_retry(
                        config,
                        b,
                        key,
                        &mut authorize,
                    )?;
                    report.advanced += u64::from(result.advanced);
                }
                _ => (), // Later stages are not yet executable by this runner.
            }
            Ok(())
        })();
        match result {
            Err(Error::Forbidden) => return Err(Error::Forbidden),
            Err(error) => report.deferred.push((key.into(), error)),
            Ok(()) => (),
        }
    }
    Ok(report)
}
