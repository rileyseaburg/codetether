//! Explicit operator-run, create-only import of pinned legacy provider secrets.
use super::{directory, id, input};
use crate::{
    http::{Header, Request},
    json::{self, Object, Value},
    timestamp::Timestamp,
    vault::{Error, Store},
};
pub struct Import<'a> {
    pub legacy_prefix: &'a str,
    pub source_version: &'a str,
    pub tenant: &'a str,
    pub user: &'a str,
    pub provider: &'a str,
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
pub fn run(
    store: &Store,
    request: Import<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Receipt, Error> {
    if !id(request.provider)
        || [request.tenant, request.user]
            .iter()
            .any(|s| s.is_empty() || s.len() > 1024 || s.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    let source = store.resolve(request.source_version)?;
    let safe_user = request.user.replace(['/', '\\'], "_");
    let expected = store.version(
        &format!(
            "{}/{safe_user}/api-keys/{}",
            request.legacy_prefix, request.provider
        ),
        source.number(),
    )?;
    if expected != source {
        return Err(Error::Invalid);
    }
    let secret = store.read(&source, &mut authorize)?.ok_or(Error::Invalid)?;
    let legacy = secret.data();
    if legacy.get("user_id") != Some(&Value::String(request.user.into()))
        || legacy.get("provider_id") != Some(&Value::String(request.provider.into()))
    {
        return Err(Error::Forbidden);
    }
    // Never guess ownership from the old sanitized pathname alone.
    let mut fields = Object::new();
    for key in ["provider_id", "api_key", "provider_name", "base_url"] {
        if let Some(value) = legacy.get(key) {
            fields.insert(key.into(), value.clone());
        }
    }
    let mut data = input(&Request {
        method: "POST".into(),
        target: super::PATH.into(),
        headers: vec![Header {
            name: "content-type".into(),
            value: b"application/json".to_vec(),
        }],
        trailers: vec![],
        body: json::encode(&Value::Object(fields)).into_bytes(),
    })?;
    let timestamp = legacy.get("updated_at").ok_or(Error::Invalid)?;
    Timestamp::from_value(timestamp).map_err(|_| Error::Invalid)?;
    data.insert("updated_at".into(), timestamp.clone());
    data.insert("tenant_id".into(), Value::String(request.tenant.into()));
    data.insert("user_id".into(), Value::String(request.user.into()));
    data.insert(
        "legacy_source_version".into(),
        Value::String(source.reference()),
    );
    let destination = format!(
        "{}/{}",
        directory(&(request.tenant.into(), request.user.into())),
        request.provider
    );
    if let Some(version) = store.current(&destination, &mut authorize)? {
        let existing = store.read(&version, &mut authorize)?;
        if existing.as_ref().is_some_and(|v| v.data() == &data) {
            return Ok(Receipt {
                outcome: Outcome::AlreadyPresent,
                destination: version.reference(),
            });
        }
        // Even a soft-deleted destination has history: never revive/overwrite it.
        return Err(Error::Rejected(409));
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    if !request.apply {
        return Ok(Receipt {
            outcome: Outcome::Preview,
            destination: store.version(&destination, 1)?.reference(),
        });
    }
    let version = store.write(&destination, &data, 0, &mut authorize)?;
    let confirmed = store
        .read(&version, &mut authorize)
        .map_err(|_| Error::Unknown)?
        .ok_or(Error::Unknown)?;
    if confirmed.data() != &data {
        return Err(Error::Unknown);
    }
    Ok(Receipt {
        outcome: Outcome::Imported,
        destination: version.reference(),
    })
}
