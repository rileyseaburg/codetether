//! Reconcile a known remote review against an existing durable publication.
//! Never creates a reservation or posts another review.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_publish::Gateway,
    github_review_publish::Message,
    usage::Config,
};
use crate::{
    github::{
        client::Client,
        review::Receipt,
        review_verify::{ExistingReview, VerificationError},
    },
    http::Request,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub struct Target<'a> {
    pub review_id: u64,
    pub app_slug: &'a str,
}
fn stored(
    config: &Config,
    binding: &Binding<'_>,
    message: &Message<'_>,
    confirmed: Option<u64>,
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
    let row=one(&mut c,"SELECT to_jsonb(p) FROM github_review_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR UPDATE",&args)?.ok_or(Error::Forbidden)?;
    if text(&row, "workspace_id")? != Some(binding.workspace)
        || text(&row, "worker")? != Some(binding.worker)
        || text(&row, "model")? != Some(binding.model)
        || text(&row, "body")? != Some(message.review.body)
        || text(&row, "commit_sha")? != Some(message.review.commit)
        || text(&row, "event")? != Some(message.review.event.request())
        || row.get("pr_number") != Some(&Value::from(message.review.number))
    {
        return Err(Error::Conflict);
    }
    if !matches!(text(&row, "state")?, Some("reserved" | "unknown" | "sent")) {
        return Err(Error::Conflict);
    }
    if let Some(id) = confirmed {
        if text(&row, "state")? == Some("sent") && row.get("review_id") != Some(&Value::from(id)) {
            return Err(Error::Conflict);
        }
        one(&mut c,"WITH updated AS (UPDATE github_review_publications SET state='sent',review_id=$5::bigint,updated_at=NOW() WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 RETURNING attempt) SELECT to_jsonb(updated) FROM updated",&[args[0],args[1],args[2],args[3],Some(&id.to_string())])?.ok_or(Error::Unavailable)?;
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
impl<A: Authenticate> Runtime<A> {
    /// The app slug and binding are trusted integration configuration. A known
    /// review ID may be supplied by an operator investigating unknown delivery.
    pub fn reconcile_github_review(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        message: &Message<'_>,
        target: &Target<'_>,
        credential: &Request,
    ) -> Result<Receipt, Error> {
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
        let expected = ExistingReview {
            review: &message.review,
            id: target.review_id,
            app_slug: target.app_slug,
        };
        let mut gate_error = None;
        let receipt = client.verify_review(&expected, || {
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
        stored(
            &self.database,
            binding,
            message,
            Some(receipt.id),
            authorize,
        )?;
        Ok(receipt)
    }
}

impl<A: Authenticate> Runtime<A> {
    /// No match leaves the durable attempt unresolved and never enables a retry.
    pub fn discover_github_review(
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
        let result = client.find_review(&message.review, app_slug, || {
            stored(&self.database, binding, message, None, authorize).map_err(|e| {
                gate_error = Some(e);
                VerificationError::Forbidden
            })
        });
        if let Some(error) = gate_error {
            return Err(error);
        }
        let found = result.map_err(|e| match e {
            VerificationError::Invalid => Error::Invalid,
            VerificationError::Forbidden => Error::Forbidden,
            VerificationError::Unavailable => Error::Unavailable,
            VerificationError::Mismatch => Error::Conflict,
        })?;
        if let Some(receipt) = &found {
            stored(
                &self.database,
                binding,
                message,
                Some(receipt.id),
                authorize,
            )?;
        }
        Ok(found)
    }
}
