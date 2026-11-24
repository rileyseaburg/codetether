//! Transfer a complete untouched legacy issue queue, preserving FIFO ordering.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_issue_inbox::Binding,
    forgejo_legacy_transfer::{self, Source},
    usage::Config,
};
use crate::{
    forgejo::legacy_inbox::{self, Stage},
    json::{Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Transferred(usize),
    Duplicate(usize),
    RequiresReconciliation,
    Empty,
}
/// Bounded migration operation. Any attempted, mixed or oversized group stays intact.
pub fn transfer(
    config: &Config,
    b: &Binding<'_>,
    issue: u64,
    source: &Source<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    if issue == 0
        || issue > i64::MAX as u64
        || [b.tenant, b.workspace, b.worker, b.model, source.api_base]
            .iter()
            .any(|s| s.is_empty() || s.chars().any(char::is_control))
        || [b.tenant, b.workspace, b.worker, b.model]
            .iter()
            .any(|s| s.len() > 255)
        || source.api_base.len() > 8192
        || matches!(b.workspace, "global" | "__pending__")
    {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='5s'")
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let lock_key = format!("forgejo-inbox:{}:{}:{issue}", source.api_base, b.repository);
    let locked = one(
        &mut c,
        "SELECT jsonb_build_object('owned',pg_try_advisory_xact_lock(hashtextextended($1,0)))",
        &[Some(&lock_key)],
    )?
    .ok_or(Error::Unavailable)?;
    if locked.get("owned") != Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    c.batch("LOCK TABLE forgejo_webhook_inbox,forgejo_issue_inbox IN SHARE ROW EXCLUSIVE MODE")
        .map_err(|_| Error::Unavailable)?;
    let group = rows(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_webhook_inbox r WHERE context->>'repo'=$1 AND context->>'number'=$2 ORDER BY received_at,delivery_id LIMIT 129 FOR UPDATE",
        &[Some(b.repository), Some(&issue.to_string())],
    )?;
    let mut classify =
        || -> Result<(Vec<(Object, crate::forgejo::issue_event::Event)>, Outcome), Error> {
            if group.is_empty() {
                return Ok((vec![], Outcome::Empty));
            }
            if group.len() > 128 {
                return Ok((vec![], Outcome::RequiresReconciliation));
            }
            let mut pending = vec![];
            let mut duplicates = 0;
            for row in &group {
                let projected = legacy_inbox::project(
                    row,
                    b.repository,
                    source.api_base,
                    source.mentions,
                    source.bot,
                )
                .map_err(|e| match e {
                    legacy_inbox::Error::Forbidden => Error::Forbidden,
                    _ => Error::Invalid,
                })?;
                if projected.lock_key != lock_key {
                    return Err(Error::Conflict);
                }
                let id = text(row, "delivery_id")?.ok_or(Error::Invalid)?;
                if let Some(old) = one(
                    &mut c,
                    "SELECT to_jsonb(t) FROM forgejo_legacy_transfers t WHERE delivery_id=$1",
                    &[Some(id)],
                )? {
                    if text(&old, "tenant_id")? != Some(b.tenant)
                        || text(&old, "workspace_id")? != Some(b.workspace)
                        || text(&old, "worker")? != Some(b.worker)
                        || text(&old, "model")? != Some(b.model)
                        || text(&old, "repository")? != Some(b.repository)
                    {
                        return Err(Error::Conflict);
                    }
                    if !matches!(projected.stage, Stage::Complete) {
                        return Err(Error::Conflict);
                    }
                    duplicates += 1;
                    continue;
                }
                match projected.stage {
                    Stage::Unstarted(event) => pending.push((row.clone(), event)),
                    _ => return Ok((vec![], Outcome::RequiresReconciliation)),
                }
            }
            if duplicates == group.len() {
                return Ok((vec![], Outcome::Duplicate(duplicates)));
            }
            if duplicates > 0 {
                return Ok((vec![], Outcome::RequiresReconciliation));
            }
            let native=one(&mut c,"SELECT jsonb_build_object('exists',EXISTS(SELECT 1 FROM forgejo_issue_inbox WHERE tenant_id=$1 AND repository=$2 AND context->>'number'=$3))",&[Some(b.tenant),Some(b.repository),Some(&issue.to_string())])?.ok_or(Error::Unavailable)?;
            if native.get("exists") == Some(&Value::Bool(true)) {
                return Ok((vec![], Outcome::RequiresReconciliation));
            }
            Ok((pending, Outcome::Transferred(group.len())))
        };
    let (pending, outcome) = classify()?;
    for (row, event) in pending {
        let id = text(&row, "delivery_id")?.ok_or(Error::Invalid)?;
        if super::forgejo_recovery_runtime::paused(b.repository, issue) {
            return Err(Error::Conflict);
        }
        forgejo_legacy_transfer::record(&mut c, b, id, &event, &row)?;
        c.query("UPDATE forgejo_issue_inbox SET received_at=$4::timestamptz,next_dispatch_at=$4::timestamptz,legacy_delivery_order=$5 WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(&event.delivery_key()),text(&row,"received_at")?,Some(id)]).map_err(|_|Error::Unavailable)?;
    }
    authorize(&workspace)?;
    if super::forgejo_recovery_runtime::paused(b.repository, issue) {
        return Err(Error::Conflict);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(outcome)
}

impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    pub fn transfer_forgejo_legacy_group(
        &self,
        binding: &Binding<'_>,
        issue: u64,
        source: &Source<'_>,
        credential: &crate::http::Request,
    ) -> Result<Outcome, Error> {
        let subject = self.issue_subject(binding, credential)?;
        transfer(&self.database, binding, issue, source, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }
}
