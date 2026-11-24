//! Native immutable issue intake, isolated from legacy Python dispatch.
pub use super::forgejo_review_inbox::Binding;
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    forgejo::issue_event::Event,
    json::{self, Object, Value},
};

/// `true` means a new committed receipt. Duplicates still require authorization.
/// The callback revalidates service identity and workspace automation grants.
/// No provider call or task execution occurs here.
pub fn accept(
    config: &Config,
    binding: &Binding<'_>,
    event: &Event,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    if binding.repository != event.repository() {
        return Err(Error::Forbidden);
    }
    if [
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
    let check_pause = || {
        if super::forgejo_recovery_runtime::paused(binding.repository, event.issue_number()) {
            Err(Error::Conflict)
        } else {
            Ok(())
        }
    };
    check_pause()?;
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
    let key = event.delivery_key();
    let context = Value::Object(event.context().clone());
    let inserted=one(&mut c,"WITH inserted AS (INSERT INTO forgejo_issue_inbox(tenant_id,repository,delivery_key,event_name,payload_digest,workspace_id,worker,model,context) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9::jsonb) ON CONFLICT DO NOTHING RETURNING delivery_key) SELECT to_jsonb(inserted) FROM inserted",
        &[Some(binding.tenant),Some(binding.repository),Some(&key),Some(event.event()),Some(event.digest()),Some(binding.workspace),Some(binding.worker),Some(binding.model),Some(&json::encode(&context))])?.is_some();
    let stored=one(&mut c,"SELECT to_jsonb(r) FROM forgejo_issue_inbox r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 FOR UPDATE",&[Some(binding.tenant),Some(binding.repository),Some(&key)])?.ok_or(Error::Unavailable)?;
    // Repo and system hooks may use different event/header names for one comment.
    // Stable logical identity deduplicates them; changed context is never replaced.
    if text(&stored, "workspace_id")? != Some(binding.workspace)
        || text(&stored, "worker")? != Some(binding.worker)
        || text(&stored, "model")? != Some(binding.model)
        || stored.get("context") != Some(&context)
    {
        return Err(Error::Conflict);
    }
    check_pause()?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(inserted)
}

impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    pub fn accept_forgejo_issue(
        &self,
        binding: &Binding<'_>,
        event: &Event,
        credential: &crate::http::Request,
    ) -> Result<bool, Error> {
        let subject = super::forgejo_runtime::verified(self, credential, binding.tenant)
            .map_err(|_| Error::Forbidden)?
            .get("user_id")
            .cloned()
            .ok_or(Error::Forbidden)?;
        accept(&self.database, binding, event, |_| {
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
    }
}
