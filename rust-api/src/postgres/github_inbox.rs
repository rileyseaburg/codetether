//! Durable GitHub mention intake. No outbound I/O or execution before commit.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    github::{mention::Mentions, payload, webhook::Envelope},
    json::{self, Object, Value},
};

pub struct Binding<'a> {
    pub tenant: &'a str,
    pub installation: u64,
    pub repository: &'a str,
    pub workspace: &'a str,
    pub worker: &'a str,
    pub model: &'a str,
}
/// The caller must revalidate the service credential and workspace grants inside
/// `authorize`. `None` means no actionable mention, not a queued delivery.
pub fn accept(
    config: &Config,
    binding: &Binding<'_>,
    envelope: &Envelope,
    slug: &str,
    mentions: &Mentions,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<bool>, Error> {
    if binding.installation == 0
        || binding.installation > i64::MAX as u64
        || [
            binding.tenant,
            binding.workspace,
            binding.worker,
            binding.model,
        ]
        .iter()
        .any(|v| v.is_empty() || v.len() > 255 || v.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    let Some(context) = payload::extract(envelope, slug, mentions) else {
        return Ok(None);
    };
    if context.installation_id != binding.installation || context.repository != binding.repository {
        return Err(Error::Forbidden);
    }
    let normalized = Value::Object(Object::from([
        ("issue_number".into(), context.issue_number.into()),
        (
            "pr_number".into(),
            context.pr_number.map_or(Value::Null, Value::from),
        ),
        ("comment_id".into(), context.comment_id.into()),
        (
            "fix_requested".into(),
            Value::Bool(mentions.is_fix_request(&context.body)),
        ),
        ("body".into(), Value::String(context.body)),
        ("path".into(), Value::String(context.path)),
        ("diff_hunk".into(), Value::String(context.diff_hunk)),
        ("actor".into(), Value::String(context.actor)),
    ]));
    let encoded = json::encode(&normalized);
    let digest = envelope
        .body_digest()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect::<String>();
    let installation = binding.installation.to_string();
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
    let args = [
        Some(binding.tenant),
        Some(installation.as_str()),
        Some(binding.repository),
        Some(digest.as_str()),
    ];
    let inserted=one(&mut c,"WITH inserted AS (INSERT INTO github_mention_inbox(tenant_id,installation_id,repository,payload_digest,event_name,workspace_id,worker,model,context) VALUES($1,$2::bigint,$3,$4,$5,$6,$7,$8,$9::jsonb) ON CONFLICT DO NOTHING RETURNING payload_digest) SELECT to_jsonb(inserted) FROM inserted",&[args[0],args[1],args[2],args[3],Some(envelope.event_hint()),Some(binding.workspace),Some(binding.worker),Some(binding.model),Some(&encoded)])?.is_some();
    let receipt=one(&mut c,"SELECT to_jsonb(i) FROM github_mention_inbox i WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND payload_digest=$4 FOR UPDATE",&args)?.ok_or(Error::Unavailable)?;
    if text(&receipt, "event_name")? != Some(envelope.event_hint())
        || text(&receipt, "workspace_id")? != Some(binding.workspace)
        || text(&receipt, "worker")? != Some(binding.worker)
        || text(&receipt, "model")? != Some(binding.model)
        || receipt.get("context") != Some(&normalized)
    {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(inserted))
}

impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    /// Trusted binding and service credential are independent of the signed payload.
    pub fn accept_github_mention(
        &self,
        binding: &Binding<'_>,
        envelope: &Envelope,
        slug: &str,
        mentions: &Mentions,
        credential: &crate::http::Request,
    ) -> Result<Option<bool>, Error> {
        let subject = super::forgejo_runtime::verified(self, credential, binding.tenant)
            .map_err(|_| Error::Forbidden)?
            .get("user_id")
            .cloned()
            .ok_or(Error::Forbidden)?;
        accept(&self.database, binding, envelope, slug, mentions, |_| {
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
