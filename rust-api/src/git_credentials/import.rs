//! Explicit operator mapping of a pinned, legacy unscoped Git token.
use super::{Binding, Error, Token, text};
use crate::{
    json::Value,
    vault::{self, Store},
};

pub struct Import<'a> {
    pub source_version: &'a str,
    pub tenant: &'a str,
    pub workspace: &'a str,
    pub git_url: &'a str,
    pub apply: bool,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Preview,
    Imported,
    AlreadyPresent,
}
pub struct Receipt {
    pub outcome: Outcome,
    pub destination: String,
}
/// The caller authorizes the explicit mapping. Legacy records did not carry
/// tenant ownership; never call this as a runtime credential lookup fallback.
pub fn run(
    store: &Store,
    request: Import<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Receipt, Error> {
    let binding = Binding::new(request.tenant, request.workspace, request.git_url)?;
    let source = store.resolve(request.source_version)?;
    if source
        != store.version(
            &format!("codetether/git/{}", request.workspace),
            source.number(),
        )?
    {
        return Err(Error::Invalid);
    }
    let secret = store.read(&source, &mut authorize)?.ok_or(Error::Invalid)?;
    let legacy = secret.data();
    for (field, expected) in [
        ("tenant_id", request.tenant),
        ("workspace_id", request.workspace),
        ("git_url", request.git_url),
    ] {
        if legacy
            .get(field)
            .is_some_and(|value| value != &Value::String(expected.into()))
        {
            return Err(Error::Forbidden);
        }
    }
    let expires_at = match legacy.get("expires_at") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.as_str()),
        _ => return Err(Error::Invalid),
    };
    // Python Forgejo webhooks labelled ordinary HTTPS PATs separately.
    // Normalize only at the explicit import boundary; runtime records remain
    // canonical and must still match the configured remote exactly.
    let kind = match text(legacy, "token_type")? {
        "forgejo_pat" => "pat",
        other => other,
    };
    // Shared validation rejects app installation tokens and SSH/deploy keys.
    let mut data = binding.data(Token {
        value: text(legacy, "token")?,
        kind,
        expires_at,
    })?;
    data.insert(
        "legacy_source_version".into(),
        Value::String(source.reference()),
    );
    if let Some(version) = store.current(binding.key(), &mut authorize)? {
        let existing = store.read(&version, &mut authorize)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        if existing
            .as_ref()
            .is_some_and(|secret| secret.data() == &data)
        {
            return Ok(Receipt {
                outcome: Outcome::AlreadyPresent,
                destination: version.reference(),
            });
        }
        return Err(Error::Vault(vault::Error::Rejected(409)));
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    if !request.apply {
        return Ok(Receipt {
            outcome: Outcome::Preview,
            destination: store.version(binding.key(), 1)?.reference(),
        });
    }
    let version = store.write(binding.key(), &data, 0, &mut authorize)?;
    let confirmed = store
        .read(&version, &mut authorize)
        .map_err(|_| Error::Vault(vault::Error::Unknown))?;
    if !authorize()
        || !confirmed
            .as_ref()
            .is_some_and(|secret| secret.data() == &data)
    {
        return Err(Error::Vault(vault::Error::Unknown));
    }
    Ok(Receipt {
        outcome: Outcome::Imported,
        destination: version.reference(),
    })
}
