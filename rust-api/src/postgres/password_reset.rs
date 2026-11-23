//! Atomic consumption of existing password-reset tokens. Public callers must
//! apply admission/rate limiting before invoking this repository operation.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};

/// Uses the existing PostgreSQL pgcrypto boundary, never an external process.
/// Tokens and passwords must not be logged by the caller or database gateway.
/// An uncertain commit must be resolved by signing in or requesting a new token;
/// this operation never retries a possibly consumed reset token.
pub fn confirm(
    database: &Config,
    token: &str,
    password: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<(), Error> {
    validate(token, password)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?;
    // Refuse ambiguous legacy tokens rather than resetting multiple accounts.
    let matching = rows(
        &mut c,
        "SELECT jsonb_build_object('id',id,'expires',password_reset_expires) FROM users WHERE password_reset_token=$1 AND password_reset_expires>clock_timestamp() ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(token)],
    )?;
    if matching.len() != 1 {
        return Err(Error::Invalid);
    }
    let id = text(&matching[0], "id")?.ok_or(Error::Unavailable)?;
    let expires = text(&matching[0], "expires")?.ok_or(Error::Unavailable)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    // Materialize the expensive hash before checking expiry again. The row lock
    // serializes competing consumers of this operation.
    let changed = one(
        &mut c,
        "WITH hashed AS MATERIALIZED (SELECT crypt($3,gen_salt('bf',12)) AS value), changed AS (UPDATE users SET password_hash=hashed.value,password_reset_token=NULL,password_reset_expires=NULL,updated_at=clock_timestamp() FROM hashed WHERE id=$1 AND password_reset_token=$2 AND password_reset_expires>clock_timestamp() RETURNING id) SELECT to_jsonb(changed) FROM changed",
        &[Some(id), Some(token), Some(password)],
    )?;
    if changed.is_none() {
        return Err(Error::Invalid);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    if one(
        &mut c,
        "SELECT jsonb_build_object('valid',true) WHERE $1::timestamptz>clock_timestamp()",
        &[Some(expires)],
    )?
    .is_none()
    {
        return Err(Error::Invalid);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
pub(super) fn validate(token: &str, password: &str) -> Result<(), Error> {
    if !(16..=256).contains(&token.len())
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        || password.chars().count() < 8
        || password.len() > 72
        || password.contains('\0')
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncation_and_invalid_tokens_before_database_access() {
        let token = "synthetic-reset-token";
        assert!(validate(token, "a password").is_ok());
        assert!(validate(token, &"x".repeat(72)).is_ok());
        for password in [
            "short".to_owned(),
            "x".repeat(73),
            "é".repeat(37),
            "password\0suffix".into(),
        ] {
            assert_eq!(validate(token, &password), Err(Error::Invalid));
        }
        for token in [
            "short",
            "reset token with spaces",
            "reset-token-with-?",
            "reset-token-with-\r\n",
        ] {
            assert_eq!(validate(token, "a password"), Err(Error::Invalid));
        }
    }
}
