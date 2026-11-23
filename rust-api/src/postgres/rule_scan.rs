//! Bounded event/health/cron rule discovery in an authorized workspace.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows, text},
    rule_dispatch::{self, Trigger},
    usage::Config,
};
use crate::{
    conversations::access::WorkspaceBinding, execution::store::Publisher, ids::Uuid, json, routing,
    timestamp::Timestamp,
};
pub struct Evaluation<'a> {
    pub workspace: &'a WorkspaceBinding,
    pub trigger: Trigger<'a>,
    pub after: Option<&'a str>,
    pub limit: u32,
    pub now: &'a Timestamp,
}
#[derive(Clone, Debug)]
pub struct Attempt {
    pub rule_id: String,
    pub run_id: String,
    pub task_id: String,
}
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub dispatched: u64,
    pub skipped: u64,
    pub failed_rules: Vec<String>,
    pub publication_failed: u64,
    pub uncertain: Option<Attempt>,
    pub next_cursor: Option<String>,
}
/// Continue with the same trigger and next_cursor until None. This is a live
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
        trigger,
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
    let (kind, key) = match trigger {
        Trigger::Cron => ("cron", ""),
        Trigger::Event { tenant, kind, data } => {
            if tenant != workspace.tenant_id() {
                return Err(Error::Forbidden);
            }
            if kind.is_empty()
                || kind.len() > 256
                || kind.contains('\0')
                || json::encode(data).len() > 256 * 1024
            {
                return Err(Error::Invalid);
            }
            ("event", kind)
        }
        Trigger::Health { check_id } => {
            if check_id.is_empty() || check_id.len() > 1024 || check_id.contains('\0') {
                return Err(Error::Invalid);
            }
            ("threshold", check_id)
        }
    };
    let mut connection = Session::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    one(&mut connection,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",
        &[Some(workspace.id()),Some(workspace.tenant_id()),Some(workspace.path())])?.ok_or(Error::Forbidden)?;
    if kind == "threshold" {
        one(&mut connection,"SELECT jsonb_build_object('id',id) FROM health_checks WHERE id=$1 AND tenant_id=$2 AND last_checked_at IS NOT NULL FOR SHARE",
            &[Some(key),Some(workspace.tenant_id())])?.ok_or(Error::Forbidden)?;
    }
    let mut candidates = rows(
        &mut connection,
        "SELECT jsonb_build_object('id',id) FROM agent_rules WHERE tenant_id=$1 AND action->>'codebase_id'=$2 AND enabled AND trigger_type=$3 AND (($3='cron' AND (next_run_at IS NULL OR next_run_at<=$7::timestamptz)) OR ($3='event' AND trigger_config->>'event_type'=$4) OR ($3='threshold' AND trigger_config->>'health_check_id'=$4)) AND ($5::text IS NULL OR id>$5) ORDER BY id LIMIT $6::integer",
        &[
            Some(workspace.tenant_id()),
            Some(workspace.id()),
            Some(kind),
            Some(key),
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
            rule_id: text(&row, "id")?.ok_or(Error::Unavailable)?.into(),
            run_id: Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated(),
            task_id: Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated(),
        };
        match rule_dispatch::dispatch(
            config,
            routing,
            rule_dispatch::Request {
                workspace,
                rule_id: &attempt.rule_id,
                run_id: &attempt.run_id,
                task_id: &attempt.task_id,
                now,
                trigger,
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
            Err(_) => report.failed_rules.push(attempt.rule_id),
        }
    }
    Ok(report)
}
