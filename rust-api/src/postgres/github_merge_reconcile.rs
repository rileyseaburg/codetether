//! Reconcile final GitHub PR state against an existing merge intent.
//! No reservation, retry, or merge request is created here.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_merge_execute::Message,
    github_publish::Gateway,
    usage::Config,
};
use crate::{
    github::{client::Client, merge::Receipt, merge_verify::Error as VerificationError},
    http::Request,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
fn stored(
    config: &Config,
    binding: &Binding<'_>,
    message: &Message<'_>,
    confirmed: Option<&str>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let install = binding.installation.to_string();
    let args = [
        Some(binding.tenant),
        Some(install.as_str()),
        Some(binding.repository),
        Some(message.operation),
    ];
    let row=one(&mut c,"SELECT to_jsonb(p) FROM github_merge_intents p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR UPDATE",&args)?.ok_or(Error::Forbidden)?;
    if text(&row, "workspace_id")? != Some(binding.workspace)
        || text(&row, "worker")? != Some(binding.worker)
        || text(&row, "model")? != Some(binding.model)
        || text(&row, "title")? != Some(message.merge.title)
        || text(&row, "message")? != Some(message.merge.message)
        || text(&row, "head_sha")? != Some(message.merge.head.to_ascii_lowercase().as_str())
        || text(&row, "method")? != Some(message.merge.method.as_str())
        || row.get("pr_number") != Some(&Value::from(message.merge.number))
    {
        return Err(Error::Conflict);
    }
    if !matches!(
        text(&row, "state")?,
        Some("reserved" | "unknown" | "merged")
    ) {
        return Err(Error::Conflict);
    }
    if let Some(commit) = confirmed {
        if text(&row, "state")? == Some("merged") && text(&row, "merge_sha")? != Some(commit) {
            return Err(Error::Conflict);
        }
        one(&mut c,"WITH updated AS (UPDATE github_merge_intents SET state='merged',merge_sha=$5,updated_at=NOW() WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 RETURNING attempt) SELECT to_jsonb(updated) FROM updated",&[args[0],args[1],args[2],args[3],Some(commit)])?.ok_or(Error::Unavailable)?;
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
impl<A: Authenticate> Runtime<A> {
    /// The app slug and binding come from trusted integration configuration.
    /// None leaves the durable intent unchanged and never permits a retry.
    pub fn reconcile_github_merge(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        message: &Message<'_>,
        app_slug: &str,
        credential: &Request,
    ) -> Result<Option<Receipt>, Error> {
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(|_| Error::Forbidden)?;
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?
            .filter(|s| !s.is_empty())
            .ok_or(Error::Forbidden)?;
        if text(&user, "tenant_id")? != Some(binding.tenant) {
            return Err(Error::Forbidden);
        }
        let now = || Timestamp::now_naive_utc().map_err(|_| Error::Unavailable);
        let authorize = |workspace: &Object| {
            gateway
                .token
                .bearer(&now()?)
                .map_err(|_| Error::Unavailable)?;
            self.authorize_github_workspace(binding, credential, subject, workspace)
        };
        stored(&self.database, binding, message, None, authorize)?;
        let client = Client::new(
            gateway.address,
            gateway
                .token
                .bearer(&now()?)
                .map_err(|_| Error::Unavailable)?,
            binding.repository,
        )
        .map_err(|_| Error::Invalid)?;
        let mut gate_error = None;
        let receipt =
            client.verify_merge(message.merge.number, message.merge.head, app_slug, || {
                stored(&self.database, binding, message, None, authorize).map_err(|e| {
                    gate_error = Some(e);
                    VerificationError::Forbidden
                })
            });
        if let Some(error) = gate_error {
            return Err(error);
        }
        let receipt = receipt.map_err(|e| match e {
            VerificationError::Invalid => Error::Invalid,
            VerificationError::Forbidden => Error::Forbidden,
            VerificationError::Unavailable => Error::Unavailable,
            VerificationError::Mismatch => Error::Conflict,
        })?;
        if let Some(ref found) = receipt {
            stored(
                &self.database,
                binding,
                message,
                Some(&found.commit),
                authorize,
            )?;
        }
        Ok(receipt)
    }
}
