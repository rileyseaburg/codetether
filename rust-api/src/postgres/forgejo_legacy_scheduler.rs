//! Bounded, authorized transfer of untouched legacy issue groups.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_issue_inbox::Binding,
    forgejo_legacy_group::{self, Outcome},
    forgejo_legacy_transfer::Source,
    usage::Config,
};
use crate::json::Object;

#[derive(Debug, Default)]
pub struct Report {
    pub next: Option<u64>,
    pub transferred: usize,
    pub reconciliation: Vec<u64>,
    pub deferred: Vec<(u64, Error)>,
}

pub fn tick(
    config: &Config,
    binding: &Binding<'_>,
    source: &Source<'_>,
    after: Option<u64>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Report, Error> {
    if after.is_some_and(|n| n == 0 || n > i64::MAX as u64) {
        return Err(Error::Invalid);
    }
    let mut c = super::forgejo_status_resolution::begin(config)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(binding.tenant), Some(binding.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let cursor = after.unwrap_or(0).to_string();
    let mut groups = rows(
        &mut c,
        include_str!("../../sql/pending_forgejo_legacy_groups.sql"),
        &[
            Some(binding.repository),
            Some(source.api_base),
            Some(&cursor),
        ],
    )?;
    authorize(&workspace)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    drop(c);
    let more = groups.len() > 8;
    groups.truncate(8);
    let mut report = Report::default();
    for row in groups {
        let issue = text(&row, "issue")?
            .ok_or(Error::Invalid)?
            .parse::<u64>()
            .map_err(|_| Error::Invalid)?;
        if more {
            report.next = Some(issue);
        }
        match forgejo_legacy_group::transfer(config, binding, issue, source, &mut authorize) {
            Ok(Outcome::Transferred(count)) => report.transferred += count,
            Ok(Outcome::RequiresReconciliation) => report.reconciliation.push(issue),
            Ok(Outcome::Empty | Outcome::Duplicate(_)) => (),
            Err(Error::Forbidden) => return Err(Error::Forbidden),
            Err(error) => report.deferred.push((issue, error)),
        }
    }
    Ok(report)
}

impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    pub fn tick_forgejo_legacy_groups(
        &self,
        binding: &Binding<'_>,
        source: &Source<'_>,
        after: Option<u64>,
        credential: &crate::http::Request,
    ) -> Result<Report, Error> {
        let subject = self.issue_subject(binding, credential)?;
        tick(&self.database, binding, source, after, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }
}
