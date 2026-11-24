//! Durable status intent, isolated from Python dispatch and native execution.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    usage::Config,
};
use crate::{
    forgejo::status_event::Event,
    json::{self, Object, Value},
};

/// Store a verified status only for an explicitly enabled repository binding.
/// `enabled` comes from trusted configuration, never the webhook. The callback
/// revalidates service identity and workspace grants, including before commit.
/// Returns true for a new committed receipt, false for an identical replay.
/// This does not resolve a PR, grant execution authority, or dispatch any work.
pub fn accept(
    config: &Config,
    binding: &Binding<'_>,
    event: &Event,
    enabled: bool,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    if !enabled || binding.repository != event.repository() {
        return Err(Error::Forbidden);
    }
    if [
        binding.tenant,
        binding.workspace,
        binding.worker,
        binding.model,
    ]
    .iter()
    .any(|v| v.is_empty() || v.len() > 255 || v.chars().any(char::is_control))
        || matches!(binding.workspace, "global" | "__pending__")
    {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    connection
        .query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut connection,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(binding.tenant), Some(binding.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let intent = Value::Object(Object::from([
        ("head_sha".into(), Value::String(event.head().into())),
        ("context".into(), Value::String(event.context().into())),
        ("state".into(), Value::String(event.state().into())),
        (
            "description".into(),
            Value::String(event.description().into()),
        ),
        (
            "target_url".into(),
            Value::String(event.target_url().into()),
        ),
    ]));
    let encoded = json::encode(&intent);
    let inserted = one(&mut connection,
        "WITH inserted AS (INSERT INTO forgejo_status_inbox(tenant_id,repository,payload_digest,workspace_id,worker,model,intent) VALUES($1,$2,$3,$4,$5,$6,$7::jsonb) ON CONFLICT DO NOTHING RETURNING payload_digest) SELECT to_jsonb(inserted) FROM inserted",
        &[Some(binding.tenant), Some(binding.repository), Some(event.digest()), Some(binding.workspace), Some(binding.worker), Some(binding.model), Some(&encoded)])?.is_some();
    let saved = one(&mut connection,
        "SELECT to_jsonb(r) FROM forgejo_status_inbox r WHERE tenant_id=$1 AND repository=$2 AND payload_digest=$3 FOR UPDATE",
        &[Some(binding.tenant), Some(binding.repository), Some(event.digest())])?.ok_or(Error::Unavailable)?;
    if text(&saved, "workspace_id")? != Some(binding.workspace)
        || text(&saved, "worker")? != Some(binding.worker)
        || text(&saved, "model")? != Some(binding.model)
        || saved.get("intent") != Some(&intent)
    {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(inserted)
}
