//! Local denial of exact Keycloak access tokens, including in-flight identities.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{hash::sha256, protocol::rpc::tasks::AccessError};

pub fn digest(token: &str) -> String {
    sha256(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
/// Internal logout building block. The caller must bind the token to the
/// authenticated owner before calling; this function does not authenticate it.
/// Authorization is rechecked in the transaction before recording revocation.
pub fn revoke(
    database: &Config,
    token: &str,
    authorize: impl FnOnce() -> bool,
) -> Result<(), Error> {
    if token.is_empty() || token.len() > 65536 || token.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(Error::Invalid);
    }
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    one(&mut c,"WITH saved AS (INSERT INTO keycloak_token_revocations(token_digest) VALUES($1) ON CONFLICT(token_digest) DO UPDATE SET token_digest=EXCLUDED.token_digest RETURNING token_digest) SELECT to_jsonb(saved) FROM saved",&[Some(&digest(token))])?.ok_or(Error::Unavailable)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
pub(super) fn check(database: &Config, digest: &str) -> Result<(), AccessError> {
    let mut c = database.connect().map_err(|_| AccessError::Unavailable)?;
    let result=c.query("SELECT EXISTS(SELECT 1 FROM keycloak_token_revocations WHERE token_digest=$1) AS revoked",&[Some(digest)]).map_err(|_|AccessError::Unavailable)?;
    if result.transaction != Transaction::Idle
        || result.columns != ["revoked"]
        || !result.command.starts_with("SELECT ")
    {
        return Err(AccessError::Unavailable);
    }
    match result.rows.as_slice() {
        [row] if row.as_slice() == [Some("f".into())] => Ok(()),
        [row] if row.as_slice() == [Some("t".into())] => Err(AccessError::Unauthenticated),
        _ => Err(AccessError::Unavailable),
    }
}
