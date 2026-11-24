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
/// Operator-selected shared review routing. None covers every PR in the repository.
#[derive(Clone, Copy)]
pub struct ReviewOwner<'a> {
    pub number: Option<u64>,
    pub workspace: &'a str,
}
fn owner_workspace<'a>(owners: &[ReviewOwner<'a>], number: u64) -> Result<Option<&'a str>, Error> {
    let mut selected = None;
    for owner in owners
        .iter()
        .filter(|owner| owner.number.is_none_or(|n| n == number))
    {
        if owner.workspace.is_empty() || selected.replace(owner.workspace).is_some() {
            return Err(Error::Conflict);
        }
    }
    Ok(selected)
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
    // The compatibility entry point can resume owners in this same workspace.
    let authorize = std::cell::RefCell::new(&mut authorize);
    tick_with_owners(
        config,
        b,
        target,
        after,
        now,
        &[],
        |row| authorize.borrow_mut()(row),
        |row| {
            if text(row, "id")? != Some(b.workspace) {
                return Err(Error::Forbidden);
            }
            authorize.borrow_mut()(row)
        },
    )
}
/// Resume persisted owner associations independently of current admission routing.
#[allow(clippy::too_many_arguments)]
pub fn tick_with_owners(
    config: &Config,
    b: &Binding<'_>,
    target: &super::forgejo_issue_plans::Target<'_>,
    after: Option<&str>,
    now: &Timestamp,
    owners: &[ReviewOwner<'_>],
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    mut authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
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
                    if attached_owner(config, b, key, &current)? {
                        let result = super::forgejo_workflow_recovery_attach::attach(
                            config,
                            b,
                            key,
                            target,
                            &mut authorize,
                            &mut authorize_owner,
                        )?;
                        report.advanced += u64::from(result.advanced);
                        return Ok(());
                    }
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
                    if let Some(result) = super::forgejo_workflow_recovery_review::attach(
                        config,
                        b,
                        key,
                        target,
                        &mut authorize,
                        &mut authorize_owner,
                    )? {
                        report.advanced += u64::from(result.advanced);
                        return Ok(());
                    }
                    let pr = super::forgejo_workflow_review_target::resolve(
                        config,
                        b,
                        key,
                        target,
                        &mut authorize,
                    )?;
                    if let Some(workspace) = owner_workspace(owners, pr.number)? {
                        let attached = super::forgejo_workflow_owner_attach::attach(
                            config,
                            b,
                            key,
                            target,
                            workspace,
                            &mut authorize,
                            &mut authorize_owner,
                        )?;
                        report.advanced += u64::from(attached.advanced);
                        return Ok(());
                    }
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
                    let result = if attached_owner(config, b, key, &current)? {
                        super::forgejo_workflow_recovery_attach::observe(
                            config,
                            b,
                            key,
                            target,
                            &mut authorize,
                            &mut authorize_owner,
                        )?
                    } else {
                        super::forgejo_prepare_observation::observe_fix(
                            config,
                            b,
                            key,
                            &mut authorize,
                        )?
                    };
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
                    let result = if attached_owner(config, b, key, &current)? {
                        super::forgejo_workflow_owner_result::observe(
                            config,
                            b,
                            key,
                            target,
                            &mut authorize,
                            &mut authorize_owner,
                        )?
                    } else {
                        super::forgejo_prepare_observation::observe_review(
                            config,
                            b,
                            key,
                            &mut authorize,
                        )?
                    };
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
                    if *stage == Stage::Fix && attached_owner(config, b, key, &current)? {
                        let result = super::forgejo_workflow_recovery_attach::cancel(
                            config,
                            b,
                            key,
                            target,
                            now,
                            &mut authorize,
                            &mut authorize_owner,
                        )?;
                        report.advanced += u64::from(result.advanced);
                        return Ok(());
                    }
                    let result =
                        if *stage == Stage::Review && attached_owner(config, b, key, &current)? {
                            super::forgejo_workflow_owner_cancel::cancel(
                                config,
                                b,
                                key,
                                now,
                                &mut authorize,
                                &mut authorize_owner,
                            )?
                        } else {
                            super::forgejo_prepare_observation::cancel_pending(
                                config,
                                b,
                                key,
                                *stage,
                                now,
                                &mut authorize,
                            )?
                        };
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
                Phase::PublishReview {
                    recovery_owner: true,
                } => {
                    let result = super::forgejo_workflow_owner_result::publish(
                        config,
                        b,
                        key,
                        target,
                        &mut authorize,
                        &mut authorize_owner,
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

// Discovery only; each selected adapter rechecks and locks its authoritative state.
fn attached_owner(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    snapshot: &journal::Snapshot,
) -> Result<bool, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let link = one(
        &mut c,
        "SELECT to_jsonb(l) FROM forgejo_workflow_owner_reviews l WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4 AND owner_task_id=$5",
        &[
            Some(b.tenant),
            Some(b.repository),
            Some(key),
            Some(snapshot.state.parent_task()),
            Some(
                if matches!(
                    snapshot.state.phase(),
                    Phase::Wait(Stage::Fix)
                        | Phase::Cancel {
                            stage: Stage::Fix,
                            ..
                        }
                ) {
                    snapshot.state.review_task()
                } else {
                    snapshot.state.active_task()
                },
            ),
        ],
    )?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::Unavailable)?;
    Ok(link.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_routing_is_explicit_and_unambiguous() {
        let per_pr = ReviewOwner {
            number: Some(7),
            workspace: "review",
        };
        let all = ReviewOwner {
            number: None,
            workspace: "all",
        };
        assert_eq!(owner_workspace(&[], 7), Ok(None));
        assert_eq!(owner_workspace(&[per_pr], 8), Ok(None));
        assert_eq!(owner_workspace(&[per_pr], 7), Ok(Some("review")));
        assert_eq!(owner_workspace(&[all], 8), Ok(Some("all")));
        assert_eq!(owner_workspace(&[all, per_pr], 7), Err(Error::Conflict));
        assert_eq!(owner_workspace(&[per_pr, per_pr], 7), Err(Error::Conflict));
    }
}
