//! Reserve an immutable Vault reference before the initial signup bundle write.
//! A retry never gains permission to repeat an uncertain external write.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    json::{self, Object, Value},
    tenant_signup::{Attempt, storage},
    vault::Store,
};
#[derive(Debug, PartialEq, Eq)]
pub struct Reservation {
    /// True only after the initial insertion's COMMIT is confirmed.
    pub initial: bool,
    pub operation_id: String,
    pub user_id: String,
    pub tenant_id: String,
    pub vault_reference: String,
}
/// Authorize the retry key and submitted signup intent, not merely possession
/// of an email address. On replay, return the original identifiers/reference;
/// a freshly generated proposed attempt is never substituted for them.
///
/// The caller may save the proposed attempt only when initial=true. Otherwise
/// it must load the returned exact reference and validate the loaded attempt
/// against both this reservation and the submitted credentials before resuming.
pub fn reserve(
    config: &Config,
    retry_key: &str,
    proposed: &Attempt,
    vault: &Store,
    mut authorize: impl FnMut() -> bool,
) -> Result<Reservation, Error> {
    if !(16..=128).contains(&retry_key.len())
        || !retry_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(Error::Invalid);
    }
    let reference = storage::reference(vault, proposed)
        .map_err(|_| Error::Invalid)?
        .reference();
    let mut public = Object::from([
        (
            "org_name".into(),
            Value::String(proposed.input.org_name.clone()),
        ),
        (
            "admin_email".into(),
            Value::String(proposed.input.admin_email.clone()),
        ),
        (
            "plan".into(),
            Value::String(proposed.input.plan.as_str().into()),
        ),
    ]);
    if let Some(local) = &proposed.input.local_account {
        public.insert("local_account".into(), local.value());
    }
    let public = json::encode(&Value::Object(public));
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let initial=one(&mut c,"WITH added AS (INSERT INTO signup_intakes(request_key,operation_id,user_id,tenant_id,vault_reference,public_input) VALUES($1,$2,$3,$4,$5,$6::jsonb) ON CONFLICT DO NOTHING RETURNING request_key) SELECT to_jsonb(added) FROM added",&[Some(retry_key),Some(&proposed.operation_id),Some(&proposed.user_id),Some(&proposed.tenant_id),Some(&reference),Some(&public)])?.is_some();
    let row=one(&mut c,"SELECT jsonb_build_object('operation_id',operation_id,'user_id',user_id,'tenant_id',tenant_id,'vault_reference',vault_reference) FROM signup_intakes WHERE request_key=$1 AND public_input=$2::jsonb FOR UPDATE",&[Some(retry_key),Some(&public)])?.ok_or(Error::Conflict)?;
    let field = |key| {
        text(&row, key)?
            .map(str::to_owned)
            .ok_or(Error::Unavailable)
    };
    let result = Reservation {
        initial,
        operation_id: field("operation_id")?,
        user_id: field("user_id")?,
        tenant_id: field("tenant_id")?,
        vault_reference: field("vault_reference")?,
    };
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
impl Reservation {
    /// Bind a recovered bundle to the durable reservation before provisioning.
    /// Request authorization and submitted-credential checks remain required.
    pub fn matches(&self, attempt: &Attempt) -> bool {
        self.operation_id == attempt.operation_id
            && self.user_id == attempt.user_id
            && self.tenant_id == attempt.tenant_id
    }
}
