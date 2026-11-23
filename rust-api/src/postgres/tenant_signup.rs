//! Atomic local enrollment for Keycloak-backed signup. The caller authorizes a
//! specific signup attempt and retains its IDs and exact secret versions.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    tenant_provisioning::{Intent, Request},
    usage::Config,
};
use crate::{identity::tenant_realm::Import, json::Value};

/// Reserve the user and an unsent realm operation together. Never adopt an
/// existing user by email or ID. Replays require the exact retained intent and
/// a record originally created by this enrollment path.
pub fn prepare(
    config: &Config,
    import: &Import,
    request: Request<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<(), Error> {
    prepare_account(config, import, request, None, &mut authorize)
}
pub fn prepare_account(
    config: &Config,
    import: &Import,
    request: Request<'_>,
    local: Option<(&str, &crate::tenant_signup::LocalAccount)>,
    mut authorize: impl FnMut() -> bool,
) -> Result<(), Error> {
    if local.is_some_and(|(password, _)| {
        password.chars().count() < 8 || password.len() > 72 || password.contains('\0')
    }) {
        return Err(Error::Invalid);
    }
    let intent = Intent::new(import, request)?;
    let manifest = import.manifest().map_err(|_| Error::Invalid)?;
    let Some(Value::Array(users)) = manifest.get("users") else {
        return Err(Error::Invalid);
    };
    let [Value::Object(admin)] = users.as_slice() else {
        return Err(Error::Invalid);
    };
    if text(admin, "id")? != Some(request.user) {
        return Err(Error::Invalid);
    }
    let email = text(admin, "email")?.ok_or(Error::Invalid)?;
    let first = text(admin, "firstName")?.ok_or(Error::Invalid)?;
    let last = text(admin, "lastName")?.ok_or(Error::Invalid)?;
    // Public signup cannot assert proof of email ownership.
    if admin.get("emailVerified") != Some(&Value::Bool(false)) {
        return Err(Error::Invalid);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    // Serialize matching attempts before looking for the user; hash collisions
    // only cause extra serialization, never authorization or identity matches.
    c.query(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 127))",
        &[Some(request.user)],
    )
    .map_err(|_| Error::Unavailable)?;
    // Match the coordinator's user-before-operation lock order on replay.
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 FOR UPDATE",
        &[Some(request.user)],
    )?;
    let existing = one(
        &mut c,
        "SELECT to_jsonb(o)-'intent' FROM tenant_provisioning_operations o WHERE user_id=$1 AND tenant_id=$2 AND realm_name=$3 AND operation_key=$4 AND intent=$5::jsonb AND signup_enrollment FOR UPDATE",
        &intent.params(),
    )?;
    if existing.is_none() {
        // '!' cannot be a password hash. Authentication belongs to Keycloak;
        // the password is neither copied nor hashed into this local user row.
        if let Some((password, profile)) = local {
            one(&mut c,"WITH added AS (INSERT INTO users(id,email,password_hash,first_name,last_name,status,email_verified,referral_source,tasks_limit) VALUES($1,lower($2),crypt($3,gen_salt('bf',12)),$4,$5,'active',FALSE,$6,10) ON CONFLICT DO NOTHING RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(request.user),Some(email),Some(password),profile.first_name.as_deref(),profile.last_name.as_deref(),profile.referral_source.as_deref()])?.ok_or(Error::Conflict)?;
        } else {
            one(&mut c,"WITH added AS (INSERT INTO users(id,email,password_hash,first_name,last_name,status,email_verified) VALUES($1,$2,'!',$3,$4,'pending_verification',FALSE) ON CONFLICT DO NOTHING RETURNING id) SELECT to_jsonb(added) FROM added", &[Some(request.user),Some(email),Some(first),Some(last)])?.ok_or(Error::Conflict)?;
        }
        one(&mut c,"WITH added AS (INSERT INTO tenant_provisioning_operations(user_id,tenant_id,realm_name,operation_key,intent,phase,signup_enrollment) VALUES($1,$2,$3,$4,$5::jsonb,'ready',TRUE) ON CONFLICT DO NOTHING RETURNING user_id) SELECT to_jsonb(added) FROM added", &intent.params())?.ok_or(Error::Conflict)?;
    }
    let user = one(&mut c,"SELECT jsonb_build_object('status',status,'tenant_id',tenant_id,'email',email,'local_password',password_hash!='!') FROM users WHERE id=$1 FOR UPDATE", &[Some(request.user)])?.ok_or(Error::Conflict)?;
    if user.get("local_password") != Some(&Value::Bool(local.is_some())) {
        return Err(Error::Conflict);
    }
    if !matches!(
        text(&user, "status")?,
        Some("active" | "pending_verification")
    ) {
        return Err(Error::Forbidden);
    }
    if text(&user, "email")?
        != Some(
            if local.is_some() {
                email.to_lowercase()
            } else {
                email.into()
            }
            .as_str(),
        )
        || text(&user, "tenant_id")?.is_some_and(|id| id != intent.tenant)
    {
        return Err(Error::Conflict);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
