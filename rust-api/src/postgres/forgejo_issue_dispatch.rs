//! Reconstruct a durable issue handoff without trusting caller-supplied prompts.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::{self, Target},
    usage::Config,
};
use crate::{
    forgejo::{
        issue_prompt,
        task_creation::{Create, Created, Operation},
    },
    json::{self, Object, Value},
};

/// One attempt from accepted receipt to remote task. A scheduler may call this
/// again after failure; it must not invent a new creation key or prompt.
pub fn dispatch(
    config: &Config,
    binding: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Created, Error> {
    let plan = forgejo_issue_plans::resolve(config, binding, key, target, &mut authorize)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let row = one(&mut c,
        "SELECT to_jsonb(r) FROM forgejo_issue_inbox r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 FOR UPDATE",
        &[Some(binding.tenant), Some(binding.repository), Some(key)])?.ok_or(Error::Forbidden)?;
    if text(&row, "workspace_id")? != Some(binding.workspace)
        || text(&row, "worker")? != Some(binding.worker)
        || text(&row, "model")? != Some(binding.model)
    {
        return Err(Error::Conflict);
    }
    let saved = one(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_task_creation r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",
        &[Some(binding.tenant), Some(binding.repository), Some(key)],
    )?;
    let payload = if let Some(saved) = saved {
        // Retain even an older prompt template and caller-selected creation key.
        // deliver() checks this payload against the authoritative ledger again.
        if text(&saved, "gateway")? != Some(target.address.to_string().as_str()) {
            return Err(Error::Conflict);
        }
        saved.get("payload").cloned().ok_or(Error::Unavailable)?
    } else {
        let Some(Value::Object(context)) = row.get("context") else {
            return Err(Error::Invalid);
        };
        let prompt = issue_prompt::build(&plan, text(context, "body")?.ok_or(Error::Invalid)?)
            .map_err(|_| Error::Invalid)?;
        Create {
            operation: Operation::Fix,
            prompt: &prompt,
            idempotency_key: &creation_key(binding.tenant, binding.repository, key),
            issue: plan.number,
            pull_request: plan.pull_request,
            head_sha: &plan.head_sha,
            actor: text(context, "actor_login")?.ok_or(Error::Invalid)?,
            comment: number(context, "comment_id")?,
        }
        .payload()
        .map_err(|_| Error::Invalid)?
    };
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    // Release locks before entering the creation ledger's own transactions.
    // Its checks fence changes between reconstruction and admission/delivery.
    let request = request(&payload)?;
    super::forgejo_task_creation::deliver(
        config,
        binding,
        key,
        target.address,
        target.token,
        &request,
        authorize,
    )
}
fn number(value: &Object, field: &str) -> Result<u64, Error> {
    match value.get(field) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
fn request(payload: &Value) -> Result<Create<'_>, Error> {
    let Value::Object(value) = payload else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(metadata)) = value.get("metadata") else {
        return Err(Error::Invalid);
    };
    if text(value, "operation")? != Some("fix") {
        return Err(Error::Invalid);
    }
    let request = Create {
        operation: Operation::Fix,
        prompt: text(value, "prompt")?.ok_or(Error::Invalid)?,
        idempotency_key: text(value, "idempotency_key")?.ok_or(Error::Invalid)?,
        issue: number(value, "issue_index")?,
        pull_request: number(value, "pull_request_index")?,
        head_sha: text(value, "head_sha")?.ok_or(Error::Invalid)?,
        actor: text(metadata, "trigger_actor_login")?.ok_or(Error::Invalid)?,
        comment: number(metadata, "comment_id")?,
    };
    // No silent normalization or dropping unknown fields in a saved request.
    if request.payload().map_err(|_| Error::Invalid)? != *payload {
        return Err(Error::Conflict);
    }
    Ok(request)
}
fn creation_key(tenant: &str, repository: &str, delivery: &str) -> String {
    let encoded = json::encode(&Value::Array(vec![
        Value::String(tenant.into()),
        Value::String(repository.into()),
        Value::String(delivery.into()),
    ]));
    let digest = crate::hash::sha256(encoded.as_bytes());
    format!(
        "forgejo-issue:{}",
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_separate_tenants_and_deliveries_without_delimiter_aliases() {
        let key = creation_key("a", "b", "c");
        assert_eq!(key, creation_key("a", "b", "c"));
        assert_ne!(key, creation_key("d", "b", "c"));
        assert_ne!(key, creation_key("a", "b", "d"));
        assert_ne!(creation_key("a:b", "c", "d"), creation_key("a", "b:c", "d"));
        assert_eq!(key.len(), 78);
    }
    #[test]
    fn saved_payload_is_exact_and_bounded() {
        let payload = Create {
            operation: Operation::Fix,
            prompt: "old template",
            idempotency_key: "previous-key",
            issue: 9,
            pull_request: 7,
            head_sha: &"a".repeat(40),
            actor: "human",
            comment: 17,
        }
        .payload()
        .unwrap();
        let decoded = request(&payload).unwrap();
        assert_eq!(decoded.prompt, "old template");
        assert_eq!(decoded.idempotency_key, "previous-key");
        assert_eq!(decoded.payload().unwrap(), payload);
        let Value::Object(mut changed) = payload else {
            panic!()
        };
        changed.insert("unexpected".into(), Value::Bool(true));
        assert!(matches!(
            request(&Value::Object(changed)),
            Err(Error::Conflict)
        ));
    }
}
