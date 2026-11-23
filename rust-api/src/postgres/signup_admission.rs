//! Deployment-wide fixed-window admission using the database clock.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
pub fn admit(config: &Config, limit: u32) -> Result<bool, Error> {
    if !(1..=10000).contains(&limit) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row = one(
        &mut c,
        "WITH admitted AS (INSERT INTO signup_admission(singleton,window_started,requests) VALUES(TRUE,statement_timestamp(),1) ON CONFLICT(singleton) DO UPDATE SET window_started=CASE WHEN signup_admission.window_started <= statement_timestamp()-INTERVAL '60 seconds' THEN statement_timestamp() ELSE signup_admission.window_started END, requests=CASE WHEN signup_admission.window_started <= statement_timestamp()-INTERVAL '60 seconds' THEN 1 ELSE signup_admission.requests+1 END WHERE signup_admission.requests < $1::integer OR signup_admission.window_started <= statement_timestamp()-INTERVAL '60 seconds' RETURNING requests) SELECT to_jsonb(admitted) FROM admitted",
        &[Some(&limit.to_string())],
    )?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(row.is_some())
}
