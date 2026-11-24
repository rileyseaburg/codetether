//! Bounded discovery of status receipts not yet mapped to a native repair.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_issue_inbox::Binding,
    forgejo_status_admission::{self, Sources},
    usage::Config,
};
use crate::{json::Object, timestamp::Timestamp};
#[derive(Debug, Default)]
pub struct Report {
    pub next: Option<String>,
    pub admitted: u64,
    pub reused: u64,
    pub deferred: Vec<(String, Error)>,
}
pub fn tick(
    config: &Config,
    b: &Binding<'_>,
    sources: &Sources<'_>,
    after: Option<&str>,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Report, Error> {
    if !sources.enabled {
        return Err(Error::Forbidden);
    }
    if after.is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(Error::Invalid);
    }
    let mut c = super::forgejo_status_resolution::begin(config)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(b.tenant), Some(b.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let mut pending = rows(
        &mut c,
        include_str!("../../sql/pending_forgejo_status.sql"),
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
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    drop(c);
    let more = pending.len() > 32;
    pending.truncate(32);
    let mut report = Report::default();
    if more {
        report.next = pending
            .last()
            .map(|r| text(r, "digest").and_then(|v| v.map(str::to_owned).ok_or(Error::Invalid)))
            .transpose()?;
    }
    for row in pending {
        let digest = text(&row, "digest")?.ok_or(Error::Invalid)?;
        match forgejo_status_admission::admit(config, b, digest, sources, now, &mut authorize) {
            Ok(result) if result.created => report.admitted += 1,
            Ok(_) => report.reused += 1,
            Err(Error::Forbidden) => return Err(Error::Forbidden),
            Err(error) => report.deferred.push((digest.into(), error)),
        }
    }
    Ok(report)
}
