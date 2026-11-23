//! One versioned Vault write retains the entire signup attempt. No credentials
//! are split across writes and no secret content enters a database journal.
use super::{Attempt, Input};
use crate::{
    json::{self, Object, Value},
    vault::{self, Store, Version},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Vault(vault::Error),
}
fn string(o: &Object, key: &str) -> Result<String, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(Error::Invalid),
    }
}
fn uuid(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && &s[12..13] == "4"
        && matches!(&s[16..17], "8" | "9" | "a" | "b")
}
fn restore(o: &Object) -> Result<Attempt, Error> {
    if !matches!(o.len(), 10 | 11) || !matches!(o.get("plan"), Some(Value::String(_))) {
        return Err(Error::Invalid);
    }
    if (o.len() == 10 && o.get("schema") != Some(&Value::String("codetether.signup.v1".into())))
        || (o.len() == 11
            && (o.get("schema") != Some(&Value::String("codetether.signup.v2".into()))
                || !matches!(o.get("local_account"), Some(Value::Object(_)))))
    {
        return Err(Error::Invalid);
    }
    let mut request = Object::from_iter(
        ["org_name", "admin_email", "admin_password", "plan"]
            .map(|key| (key.into(), o.get(key).cloned().unwrap_or(Value::Null))),
    );
    if let Some(v) = o.get("local_account") {
        request.insert("local_account".into(), v.clone());
    }
    let input = Input::parse(json::encode(&Value::Object(request)).as_bytes())
        .map_err(|_| Error::Invalid)?;
    let operation_id = string(o, "operation_id")?;
    let user_id = string(o, "user_id")?;
    let tenant_id = string(o, "tenant_id")?;
    let slug = string(o, "slug")?;
    let api_secret = string(o, "api_secret")?;
    if ![&operation_id, &user_id, &tenant_id]
        .iter()
        .all(|s| uuid(s))
        || operation_id == user_id
        || user_id == tenant_id
        || operation_id == tenant_id
    {
        return Err(Error::Invalid);
    }
    if api_secret.len() != 64
        || !api_secret.is_ascii()
        || !uuid(&api_secret[..32])
        || !uuid(&api_secret[32..])
    {
        return Err(Error::Invalid);
    }
    let base = input
        .org_name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    if slug != format!("{base}-{}", &tenant_id[..6]) {
        return Err(Error::Invalid);
    }
    Ok(Attempt {
        input,
        operation_id,
        user_id,
        tenant_id,
        slug,
        api_secret,
    })
}
fn data(attempt: &Attempt) -> Result<Object, Error> {
    let mut o = Object::from_iter(
        [
            ("schema", "codetether.signup.v1"),
            ("org_name", attempt.input.org_name.as_str()),
            ("admin_email", attempt.input.admin_email.as_str()),
            ("admin_password", attempt.input.password()),
            ("plan", attempt.input.plan.as_str()),
            ("operation_id", attempt.operation_id.as_str()),
            ("user_id", attempt.user_id.as_str()),
            ("tenant_id", attempt.tenant_id.as_str()),
            ("slug", attempt.slug.as_str()),
            ("api_secret", attempt.api_secret()),
        ]
        .map(|(k, v)| (k.into(), Value::String(v.into()))),
    );
    if let Some(local) = &attempt.input.local_account {
        o.insert(
            "schema".into(),
            Value::String("codetether.signup.v2".into()),
        );
        o.insert("local_account".into(), local.value());
    }
    restore(&o)?;
    Ok(o)
}
fn key(attempt: &Attempt) -> String {
    format!("signup-attempts/{}", attempt.operation_id)
}
/// Compute and durably retain this reference before attempting save. A lost
/// response can then be reconciled by reading the same exact version.
pub fn reference(store: &Store, attempt: &Attempt) -> Result<Version, Error> {
    data(attempt)?;
    store.version(&key(attempt), 1).map_err(Error::Vault)
}
/// Create-only write. Never overwrite or generate new IDs after an unknown
/// outcome; retain the attempt/reference and use load for reconciliation.
pub fn save(
    store: &Store,
    attempt: &Attempt,
    authorize: impl FnOnce() -> bool,
) -> Result<Version, Error> {
    store
        .write(&key(attempt), &data(attempt)?, 0, authorize)
        .map_err(Error::Vault)
}
/// Load only the requested version and validate its binding to the operation.
/// Possession of a reference alone is not permission to resume a signup.
pub fn load(
    store: &Store,
    version: &Version,
    authorize: impl FnMut() -> bool,
) -> Result<Option<Attempt>, Error> {
    if version.number() != 1 {
        return Err(Error::Invalid);
    }
    let Some(secret) = store.read(version, authorize).map_err(Error::Vault)? else {
        return Ok(None);
    };
    let attempt = restore(secret.data())?;
    if store.version(&key(&attempt), 1).map_err(Error::Vault)? != *version {
        return Err(Error::Invalid);
    }
    Ok(Some(attempt))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_or_inconsistent_bundles_are_rejected() {
        let a=Input::parse(br#"{"org_name":"Example Inc","admin_email":"owner@example.test","admin_password":"test-password"}"#).unwrap().new_attempt().unwrap();
        let original = data(&a).unwrap();
        for (key, value) in [
            ("schema", "unknown"),
            ("tenant_id", "../../escape"),
            ("user_id", a.tenant_id.as_str()),
            ("slug", "different"),
            ("api_secret", "invalid"),
            ("admin_password", "short"),
            ("plan", "admin"),
        ] {
            let mut bad = original.clone();
            bad.insert(key.into(), Value::String(value.into()));
            assert!(matches!(restore(&bad), Err(Error::Invalid)), "{key}");
        }
    }
}
