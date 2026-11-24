//! Fresh, authorized database snapshots around legacy remote-task verification.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    forgejo_issue_inbox::Binding,
    forgejo_legacy_transfer::Source,
    usage::Config,
};
use crate::{
    forgejo::{legacy_inbox, legacy_task, review_evidence::digest},
    json::{self, Object, Value},
};
#[derive(Debug)]
pub struct Verified {
    pub observation: legacy_task::Observation,
    pub source_digest: String,
}
#[derive(PartialEq)]
struct Snapshot {
    workspace: Object,
    receipt: Object,
}
fn snapshot(
    config: &Config,
    b: &Binding<'_>,
    id: &str,
    source: &Source<'_>,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL statement_timeout='5s'")
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2",
        &[Some(b.tenant), Some(b.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let receipt = one(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_webhook_inbox r WHERE delivery_id=$1",
        &[Some(id)],
    )?
    .ok_or(Error::Invalid)?;
    legacy_inbox::project(
        &receipt,
        b.repository,
        source.api_base,
        source.mentions,
        source.bot,
    )
    .map_err(|e| match e {
        legacy_inbox::Error::Forbidden => Error::Forbidden,
        _ => Error::Invalid,
    })?;
    let transferred = one(&mut c,
        "SELECT jsonb_build_object('exists',EXISTS(SELECT 1 FROM forgejo_legacy_transfers WHERE delivery_id=$1))",
        &[Some(id)])?.ok_or(Error::Unavailable)?;
    if transferred.get("exists") == Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(Snapshot { workspace, receipt })
}
/// Read-only evidence; adopting or completing work still requires atomic admission.
/// No transaction or lock is held while the provider responds.
pub fn verify(
    config: &Config,
    b: &Binding<'_>,
    id: &str,
    source: &Source<'_>,
    provider: &legacy_task::Client,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Verified, Error> {
    if id.len() != 64
        || !id.bytes().all(|c| c.is_ascii_hexdigit())
        || [b.tenant, b.workspace, b.worker, b.model]
            .iter()
            .any(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
        || matches!(b.workspace, "global" | "__pending__")
    {
        return Err(Error::Invalid);
    }
    let original = snapshot(config, b, id, source, &mut authorize)?;
    let mut local_error = None;
    let observed = provider.inspect(
        &original.receipt,
        source.api_base,
        source.mentions,
        source.bot,
        || {
            let checked = snapshot(config, b, id, source, &mut authorize).and_then(|current| {
                if current == original {
                    Ok(())
                } else {
                    Err(Error::Conflict)
                }
            });
            checked.map_err(|error| {
                local_error = Some(error);
                legacy_task::Error::Forbidden
            })
        },
    );
    if let Some(error) = local_error {
        return Err(error);
    }
    let observation = observed.map_err(|e| match e {
        legacy_task::Error::Invalid => Error::Invalid,
        legacy_task::Error::Forbidden => Error::Forbidden,
        legacy_task::Error::Conflict => Error::Conflict,
        legacy_task::Error::Unavailable => Error::Unavailable,
    })?;
    Ok(Verified {
        observation,
        source_digest: digest(json::encode(&Value::Object(original.receipt)).as_bytes()),
    })
}
impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    pub fn verify_forgejo_legacy_task(
        &self,
        binding: &Binding<'_>,
        id: &str,
        source: &Source<'_>,
        provider: &legacy_task::Client,
        credential: &crate::http::Request,
    ) -> Result<Verified, Error> {
        let subject = self.issue_subject(binding, credential)?;
        verify(&self.database, binding, id, source, provider, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }
}
