//! Atomic database stage of tenant provisioning. The orchestrator supplies a
//! stable tenant ID and a confirmed realm receipt; this stage does not create or
//! compensate external resources. Authorization must bind user, tenant, realm.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::json::Object;

#[derive(Clone, Copy)]
pub struct Intent<'a> {
    pub user: &'a str,
    pub tenant: &'a str,
    pub realm: &'a str,
    pub display_name: &'a str,
    pub plan: crate::tenant_signup::Plan,
}
#[derive(Debug, PartialEq)]
pub struct Receipt {
    pub tenant: Object,
    pub created: bool,
}
fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 255 && !s.chars().any(char::is_control)
}
/// Only an unassigned active/pending user can create a new tenant with the authorized plan. An
/// existing tenant can be returned only when this same user is already linked
/// and its realm/display name match the immutable provisioning intent.
/// A commit error has an unknown outcome; replay the same intent to reconcile.
pub fn create_and_link(
    config: &Config,
    intent: Intent<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Receipt, Error> {
    if ![
        intent.user,
        intent.tenant,
        intent.realm,
        intent.display_name,
    ]
    .iter()
    .all(|s| valid(s))
    {
        return Err(Error::Invalid);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let user=one(&mut c,"SELECT jsonb_build_object('tenant_id',tenant_id,'status',status) FROM users WHERE id=$1 FOR UPDATE",&[Some(intent.user)])?.ok_or(Error::Forbidden)?;
    if !matches!(
        text(&user, "status")?,
        Some("active" | "pending_verification")
    ) {
        return Err(Error::Forbidden);
    }
    let created = match text(&user, "tenant_id")? {
        Some(tenant) if tenant == intent.tenant => false,
        Some(_) => return Err(Error::Conflict),
        None => {
            // Never adopt an existing tenant merely because an ID/realm matches.
            one(&mut c,"WITH added AS (INSERT INTO tenants(id,realm_name,display_name,plan) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(intent.tenant),Some(intent.realm),Some(intent.display_name),Some(intent.plan.as_str())])?.ok_or(Error::Conflict)?;
            one(&mut c,"WITH linked AS (UPDATE users SET tenant_id=$2,updated_at=NOW() WHERE id=$1 AND tenant_id IS NULL RETURNING id) SELECT to_jsonb(linked) FROM linked",&[Some(intent.user),Some(intent.tenant)])?.ok_or(Error::Conflict)?;
            true
        }
    };
    let tenant=one(&mut c,"SELECT to_jsonb(t) FROM tenants t WHERE id=$1 AND realm_name=$2 AND display_name=$3 AND plan=$4 FOR UPDATE",&[Some(intent.tenant),Some(intent.realm),Some(intent.display_name),Some(intent.plan.as_str())])?.ok_or(Error::Conflict)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Receipt { tenant, created })
}
