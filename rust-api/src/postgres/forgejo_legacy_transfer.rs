//! Atomically move never-attempted legacy receipts to native intake.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::{self, Binding},
    usage::Config,
};
use crate::{
    forgejo::{
        legacy_inbox::{self, Stage},
        review_evidence::digest,
    },
    github::mention::Mentions,
    json::{self, Object, Value},
};
pub struct Source<'a> {
    pub api_base: &'a str,
    pub mentions: &'a Mentions,
    pub bot: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Transferred,
    Duplicate,
    RequiresReconciliation,
    Complete,
}
pub fn transfer(
    config: &Config,
    b: &Binding<'_>,
    id: &str,
    source: &Source<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    if [b.tenant, b.workspace, b.worker, b.model]
        .iter()
        .any(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
        || matches!(b.workspace, "global" | "__pending__")
    {
        return Err(Error::Invalid);
    }
    if id.len() != 64 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='5s'")
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(b.tenant), Some(b.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let original = one(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_webhook_inbox r WHERE delivery_id=$1",
        &[Some(id)],
    )?
    .ok_or(Error::Invalid)?;
    let projection = legacy_inbox::project(
        &original,
        b.repository,
        source.api_base,
        source.mentions,
        source.bot,
    )
    .map_err(|e| match e {
        legacy_inbox::Error::Forbidden => Error::Forbidden,
        _ => Error::Invalid,
    })?;
    let lock = one(
        &mut c,
        "SELECT jsonb_build_object('owned',pg_try_advisory_xact_lock(hashtextextended($1,0)))",
        &[Some(&projection.lock_key)],
    )?
    .ok_or(Error::Unavailable)?;
    if lock.get("owned") != Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    let current = one(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_webhook_inbox r WHERE delivery_id=$1 FOR UPDATE",
        &[Some(id)],
    )?
    .ok_or(Error::Conflict)?;
    if current != original {
        return Err(Error::Conflict);
    }
    if let Some(old) = one(
        &mut c,
        "SELECT to_jsonb(t) FROM forgejo_legacy_transfers t WHERE delivery_id=$1",
        &[Some(id)],
    )? {
        if text(&old, "tenant_id")? != Some(b.tenant)
            || text(&old, "repository")? != Some(b.repository)
            || text(&old, "workspace_id")? != Some(b.workspace)
            || text(&old, "worker")? != Some(b.worker)
            || text(&old, "model")? != Some(b.model)
        {
            return Err(Error::Conflict);
        }
        authorize(&workspace)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(Outcome::Duplicate);
    }
    let event = match projection.stage {
        Stage::Unstarted(event) => event,
        Stage::Complete => {
            authorize(&workspace)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            return Ok(Outcome::Complete);
        }
        Stage::Reconcile => {
            authorize(&workspace)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            return Ok(Outcome::RequiresReconciliation);
        }
    };
    if super::forgejo_recovery_runtime::paused(b.repository, event.issue_number()) {
        return Err(Error::Conflict);
    }
    // A legacy predecessor or follower may still own provider/Temporal work.
    // Move only isolated pristine receipts until grouped adoption is available.
    let siblings=one(&mut c,"SELECT jsonb_build_object('exists',EXISTS(SELECT 1 FROM forgejo_webhook_inbox WHERE delivery_id<>$1 AND context->>'repo'=$2 AND context->>'number'=$3))",&[Some(id),Some(b.repository),Some(&event.issue_number().to_string())])?.ok_or(Error::Unavailable)?;
    if siblings.get("exists") == Some(&Value::Bool(true)) {
        authorize(&workspace)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(Outcome::RequiresReconciliation);
    }
    record(&mut c, b, id, &event, &original)?;
    authorize(&workspace)?;
    if super::forgejo_recovery_runtime::paused(b.repository, event.issue_number()) {
        return Err(Error::Conflict);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Outcome::Transferred)
}

impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    /// Transfer an enrolled receipt under the current caller's workspace grants.
    pub fn transfer_forgejo_legacy_receipt(
        &self,
        binding: &Binding<'_>,
        id: &str,
        source: &Source<'_>,
        credential: &crate::http::Request,
    ) -> Result<Outcome, Error> {
        let subject = self.issue_subject(binding, credential)?;
        transfer(&self.database, binding, id, source, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }
}

pub(super) fn record(
    c: &mut super::Session,
    b: &Binding<'_>,
    id: &str,
    event: &crate::forgejo::issue_event::Event,
    original: &Object,
) -> Result<(), Error> {
    forgejo_issue_inbox::insert(c, b, event)?;
    let fingerprint = digest(json::encode(&Value::Object(original.clone())).as_bytes());
    c.query("INSERT INTO forgejo_legacy_transfers(delivery_id,tenant_id,repository,delivery_key,workspace_id,worker,model,source_digest) VALUES($1,$2,$3,$4,$5,$6,$7,$8)",&[Some(id),Some(b.tenant),Some(b.repository),Some(&event.delivery_key()),Some(b.workspace),Some(b.worker),Some(b.model),Some(&fingerprint)]).map_err(|_|Error::Unavailable)?;
    c.query("UPDATE forgejo_webhook_inbox SET state='acknowledged',updated_at=clock_timestamp() WHERE delivery_id=$1",&[Some(id)]).map_err(|_|Error::Unavailable)?;
    Ok(())
}
