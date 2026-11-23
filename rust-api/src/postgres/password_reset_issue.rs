//! Atomically rotate a reset token and queue its email. No account existence or
//! reset credential is returned. Public admission must precede this operation.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::ids::Uuid;

pub fn issue(
    database: &Config,
    email: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<(), Error> {
    let email = normalize(email)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let delivery = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?;
    let users = rows(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM users WHERE lower(email)=$1 ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(&email)],
    )?;
    if users.len() == 1 {
        let user = text(&users[0], "id")?.ok_or(Error::Unavailable)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        // Keep sending/sent attempts for receipt reconciliation. A delivery
        // worker must check the digest and expiry against users before sending.
        one(
            &mut c,
            "WITH changed AS (UPDATE password_reset_deliveries SET phase='superseded',updated_at=clock_timestamp() WHERE user_id=$1 AND phase='queued' RETURNING id) SELECT jsonb_build_object('count',count(*)) FROM changed",
            &[Some(user)],
        )?;
        one(&mut c,"WITH changed AS (UPDATE users SET password_reset_token=encode(gen_random_bytes(32),'hex'),password_reset_expires=clock_timestamp()+interval '1 hour' WHERE id=$1 RETURNING id,email,password_reset_token,password_reset_expires), queued AS (INSERT INTO password_reset_deliveries(id,user_id,recipient,token_sha256,expires_at) SELECT $2,id,email,encode(digest(password_reset_token,'sha256'),'hex'),password_reset_expires FROM changed RETURNING id) SELECT to_jsonb(queued) FROM queued",&[Some(user),Some(&delivery)])?.ok_or(Error::Unavailable)?;
    }
    // Unknown or ambiguous email deliberately follows the same return contract.
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
pub(super) fn normalize(email: &str) -> Result<String, Error> {
    let Some((local, domain)) = email.split_once('@') else {
        return Err(Error::Invalid);
    };
    if email.len() > 254
        || local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || email.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Invalid);
    }
    Ok(email.to_lowercase())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_email_input() {
        assert_eq!(normalize("User@Example.test").unwrap(), "user@example.test");
        for email in [
            "",
            "user",
            "@example.test",
            "user@",
            "user@@example.test",
            "user @example.test",
            "user@example.test\r\n",
        ] {
            assert!(normalize(email).is_err());
        }
        assert!(normalize(&format!("{}@example.test", "a".repeat(254))).is_err());
    }
}
