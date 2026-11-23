//! Bounded due-cronjob discovery in an authorized workspace.
use super::{
    Transaction,
    cronjob_dispatch::{self, Trigger},
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::{
    conversations::access::WorkspaceBinding, execution::store::Publisher, ids::Uuid, routing,
    timestamp::Timestamp,
};
pub struct Evaluation<'a> {
    pub workspace: &'a WorkspaceBinding,
    pub after: Option<&'a str>,
    pub limit: u32,
    pub now: &'a Timestamp,
}
#[derive(Clone, Debug)]
pub struct Attempt {
    pub job_id: String,
    pub run_id: String,
    pub task_id: String,
}
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub dispatched: u64,
    pub skipped: u64,
    pub failed_jobs: Vec<String>,
    pub publication_failed: u64,
    pub uncertain: Option<Attempt>,
    pub next_cursor: Option<String>,
}
/// The caller must authorize scheduled execution and perform budget admission.
/// Continue with the same timestamp and next_cursor until None. This is a live
/// keyset traversal, not a snapshot across pages. On uncertain commit, stop and
/// reconcile the retained IDs before deciding whether to resume.
pub fn evaluate<P: Publisher>(
    config: &Config,
    routing: &routing::Config,
    evaluation: Evaluation<'_>,
    publisher: &P,
) -> Result<Report, Error> {
    let Evaluation {
        workspace,
        after,
        limit,
        now,
    } = evaluation;
    if !workspace.may_write() {
        return Err(Error::Forbidden);
    }
    if !(1..=100).contains(&limit) || after.is_some_and(|s| s.len() > 1024 || s.contains('\0')) {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    one(&mut connection,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",
        &[Some(workspace.id()),Some(workspace.tenant_id()),Some(workspace.path())])?.ok_or(Error::Forbidden)?;
    let mut candidates = rows(
        &mut connection,
        "SELECT jsonb_build_object('id',id::text) FROM cronjobs WHERE tenant_id=$1 AND COALESCE(NULLIF(task_template->>'workspace_id',''),NULLIF(task_template->>'codebase_id',''))=$2 AND enabled AND (next_run_at IS NULL OR next_run_at<=$5::timestamptz) AND ($3::text IS NULL OR id::text>$3) ORDER BY id::text LIMIT $4::integer",
        &[
            Some(workspace.tenant_id()),
            Some(workspace.id()),
            after,
            Some(&(limit + 1).to_string()),
            Some(&now.isoformat()),
        ],
    )?;
    command(&mut connection, "ROLLBACK", Transaction::Idle)?;
    drop(connection);
    let more = candidates.len() > limit as usize;
    candidates.truncate(limit as usize);
    let mut report = Report::default();
    if more {
        report.next_cursor = candidates
            .last()
            .and_then(|row| text(row, "id").ok().flatten())
            .map(str::to_owned);
    }
    for row in candidates {
        let attempt = Attempt {
            job_id: text(&row, "id")?.ok_or(Error::Unavailable)?.into(),
            run_id: Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated(),
            task_id: Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated(),
        };
        match cronjob_dispatch::dispatch(
            config,
            routing,
            cronjob_dispatch::Request {
                workspace,
                job_id: &attempt.job_id,
                run_id: &attempt.run_id,
                task_id: &attempt.task_id,
                now,
                trigger: Trigger::Scheduled,
                user_id: None,
            },
            publisher,
        ) {
            Ok(Some(created)) => {
                report.dispatched += 1;
                report.publication_failed += u64::from(created.publication.is_err());
            }
            Ok(None) => report.skipped += 1,
            Err(Error::OutcomeUnknown) => {
                report.uncertain = Some(attempt);
                report.next_cursor = None;
                break;
            }
            Err(_) => report.failed_jobs.push(attempt.job_id),
        }
    }
    Ok(report)
}
