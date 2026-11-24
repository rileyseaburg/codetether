//! Explicit legacy recovery commits into native intake without executing work.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    forgejo_issue_inbox::{self, Binding},
    forgejo_legacy_recovery::{self, Assessment, Source, Verification},
    usage::Config,
};
use crate::json::Object;

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Local(Assessment),
    ProviderRejected(&'static str),
    Queued { delivery_key: String },
}
/// Verify the provider first, then serialize local admission and recheck authority.
/// Broad, bounded locks cover legacy writers that do not take native tenant locks.
/// This is an explicit recovery operation, never a periodic polling hot path.
pub fn recover(
    config: &Config,
    binding: &Binding<'_>,
    key: &str,
    source: &Source<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    let (candidate, event) =
        match forgejo_legacy_recovery::verify(config, binding, key, source, &mut authorize)? {
            Verification::Local(result) => return Ok(Outcome::Local(result)),
            Verification::ProviderRejected(reason) => return Ok(Outcome::ProviderRejected(reason)),
            Verification::Eligible { candidate, event } => (candidate, event),
        };
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='5s'")
        .map_err(|_| Error::Unavailable)?;
    // No provider requests while these locks are held. SHARE ROW EXCLUSIVE
    // excludes writes and competing recoveries but permits the read-only snapshot.
    c.batch("LOCK TABLE tasks, forgejo_webhook_inbox, forgejo_issue_inbox, forgejo_webhook_deliveries IN SHARE ROW EXCLUSIVE MODE").map_err(|_|Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let current = forgejo_legacy_recovery::inspect(config, binding, key, &mut authorize)?;
    if current != Assessment::Candidate(candidate) {
        return Err(Error::Conflict);
    }
    if binding.repository != event.repository() {
        return Err(Error::Forbidden);
    }
    if super::forgejo_recovery_runtime::paused(binding.repository, event.issue_number()) {
        return Err(Error::Conflict);
    }
    if !forgejo_issue_inbox::insert(&mut c, binding, &event)? {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    if super::forgejo_recovery_runtime::paused(binding.repository, event.issue_number()) {
        return Err(Error::Conflict);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Outcome::Queued {
        delivery_key: event.delivery_key(),
    })
}
impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    pub fn recover_forgejo_legacy_delivery(
        &self,
        binding: &Binding<'_>,
        key: &str,
        source: &Source<'_>,
        credential: &crate::http::Request,
    ) -> Result<Outcome, Error> {
        let subject = self.issue_subject(binding, credential)?;
        recover(&self.database, binding, key, source, |workspace| {
            self.authorize_issue_workspace(binding, credential, &subject, workspace)
        })
    }
}
