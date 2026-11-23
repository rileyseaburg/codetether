//! Atomic, authenticated PR enrollment and immutable signed-event receipts.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{forgejo::webhook::Event, json::Object};
pub struct Binding<'a> {
    pub tenant: &'a str,
    pub repository: &'a str,
    pub workspace: &'a str,
    pub worker: &'a str,
    pub model: &'a str,
}
/// Returns false for an exact replay. No network side effects occur during intake.
/// The callback must recheck the service identity and automation/workspace grants.
pub fn accept(
    config: &Config,
    binding: &Binding<'_>,
    event: &Event,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    if binding.repository != event.repository()
        || [
            binding.tenant,
            binding.workspace,
            binding.worker,
            binding.model,
        ]
        .iter()
        .any(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let number = event.number().to_string();
    let args = [
        Some(binding.tenant),
        Some(binding.repository),
        Some(number.as_str()),
    ];
    c.query("INSERT INTO forgejo_review_enrollments(tenant_id,repository,pr_number,workspace_id,worker,model) VALUES($1,$2,$3::bigint,$4,$5,$6) ON CONFLICT DO NOTHING",
        &[args[0],args[1],args[2],Some(binding.workspace),Some(binding.worker),Some(binding.model)]).map_err(|_|Error::Unavailable)?;
    let enrollment=one(&mut c,"SELECT to_jsonb(e) FROM forgejo_review_enrollments e WHERE tenant_id=$1 AND repository=$2 AND pr_number=$3::bigint FOR UPDATE",&args)?.ok_or(Error::Unavailable)?;
    if text(&enrollment, "workspace_id")? != Some(binding.workspace)
        || text(&enrollment, "worker")? != Some(binding.worker)
        || text(&enrollment, "model")? != Some(binding.model)
    {
        return Err(Error::Conflict);
    }
    let inserted=one(&mut c,"WITH r AS (INSERT INTO forgejo_review_inbox(tenant_id,repository,pr_number,payload_digest,action) VALUES($1,$2,$3::bigint,$4,$5) ON CONFLICT DO NOTHING RETURNING payload_digest) SELECT to_jsonb(r) FROM r",
        &[args[0],args[1],args[2],Some(event.digest()),Some(event.action().name())])?.is_some();
    let receipt=one(&mut c,"SELECT to_jsonb(r) FROM forgejo_review_inbox r WHERE tenant_id=$1 AND repository=$2 AND payload_digest=$3",
        &[args[0],args[1],Some(event.digest())])?.ok_or(Error::Unavailable)?;
    if receipt.get("pr_number") != Some(&event.number().into())
        || text(&receipt, "action")? != Some(event.action().name())
    {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(inserted)
}

impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    /// The binding and signing secret must come from operator-owned configuration.
    /// The service credential is independent of the signed webhook request.
    pub fn accept_forgejo_review_event(
        &self,
        binding: &Binding<'_>,
        request: &crate::http::Request,
        secret: &[u8],
        credential: &crate::http::Request,
    ) -> Result<Option<bool>, Error> {
        let Some(event) =
            crate::forgejo::webhook::verify(request, secret).map_err(|e| match e {
                crate::forgejo::webhook::Error::Signature => Error::Forbidden,
                _ => Error::Invalid,
            })?
        else {
            return Ok(None);
        };
        let subject = super::forgejo_runtime::verified(self, credential, binding.tenant)
            .map_err(|_| Error::Forbidden)?
            .get("user_id")
            .cloned()
            .ok_or(Error::Forbidden)?;
        accept(&self.database, binding, &event, |_| {
            let user = super::forgejo_runtime::verified(self, credential, binding.tenant)
                .map_err(|_| Error::Forbidden)?;
            if user.get("user_id") != Some(&subject) {
                return Err(Error::Forbidden);
            }
            let identity = self
                .authentication
                .authenticate(credential)
                .map_err(|_| Error::Forbidden)?;
            let workspace = self.authorize_rule_workspace(&identity, binding.workspace)?;
            if !workspace.may_write() || workspace.tenant_id() != binding.tenant {
                return Err(Error::Forbidden);
            }
            Ok(())
        })
        .map(Some)
    }
}
