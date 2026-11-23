//! Local-account password verification using the existing PostgreSQL crypto boundary.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::json::{Object, Value};

// Synthetic bcrypt fixture: used only to give missing accounts a real password check.
const DUMMY: &str = "$2a$12$BDPkX2WV1iGgTkJn6.H8du9.FOgTFHfjKza.sA25K.t53aVEDK7he";

/// Validate credentials and atomically record login. Returns only public user fields.
/// The caller must enforce public admission limits before invoking this expensive check.
pub fn verify(
    database: &Config,
    email: &str,
    password: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<Object, Error> {
    let email = super::password_reset_issue::normalize(email)?;
    if password.is_empty() || password.len() > 72 || password.contains('\0') {
        return Err(Error::Invalid);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
        .map_err(|_| Error::Unavailable)?;
    let rows = super::execution_claim::rows(
        &mut c,
        "SELECT jsonb_build_object('id',id,'password_hash',password_hash,'status',status) FROM users WHERE lower(email)=$1 ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(&email)],
    )?;
    let user = if rows.len() == 1 { rows.first() } else { None };
    let stored = user.and_then(|u| text(u, "password_hash").ok().flatten());
    let salt = stored.and_then(normalize_hash);
    let valid = one(
        &mut c,
        "SELECT jsonb_build_object('valid',crypt($1,$2)=$2)",
        &[Some(password), Some(salt.as_deref().unwrap_or(DUMMY))],
    )?
    .ok_or(Error::Unavailable)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let user = user.ok_or(Error::Invalid)?;
    if salt.is_none()
        || valid.get("valid") != Some(&Value::Bool(true))
        || text(user, "status")? != Some("active")
    {
        return Err(Error::Invalid);
    }
    let id = text(user, "id")?.ok_or(Error::Unavailable)?;
    let result=one(&mut c,"WITH updated AS (UPDATE users SET last_login_at=clock_timestamp(),updated_at=clock_timestamp() WHERE id=$1 AND status='active' RETURNING id,email,first_name,last_name,tasks_used_this_month,tasks_limit) SELECT to_jsonb(updated) FROM updated",&[Some(id)])?.ok_or(Error::Invalid)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
fn normalize_hash(hash: &str) -> Option<String> {
    let b = hash.as_bytes();
    if b.len() != 60
        || !matches!(b.get(..4), Some(b"$2a$") | Some(b"$2b$"))
        || b[6] != b'$'
        || !b[4..6].iter().all(u8::is_ascii_digit)
        || !b[7..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'/')
    {
        return None;
    }
    let cost = hash[4..6].parse::<u32>().ok()?;
    if !(4..=31).contains(&cost) {
        return None;
    }
    Some(format!("$2a${}", &hash[4..]))
}
