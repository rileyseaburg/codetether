//! Durable realm import followed by atomic tenant/user creation. DNS/Kubernetes
//! remain later stages. Retry never re-sends a previously reserved realm import.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    tenant_provision,
    usage::Config,
};
use crate::{
    http::client::LocalClient,
    identity::tenant_realm::{Error as RealmError, Import},
    json::{self, Object, Value},
};
/// Versions are immutable secret-store references, never plaintext secrets.
/// The trusted caller must resolve the same version to the same secret value.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub user: &'a str,
    pub display_name: &'a str,
    pub plan: crate::tenant_signup::Plan,
    pub password_version: &'a str,
    pub api_secret_version: &'a str,
}
pub(super) struct Intent {
    pub(super) user: String,
    pub(super) tenant: String,
    pub(super) realm: String,
    pub(super) key: String,
    pub(super) display_name: String,
    plan: crate::tenant_signup::Plan,
    pub(super) payload: String,
}
fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 255 && !s.chars().any(char::is_control)
}
impl Intent {
    pub(super) fn new(import: &Import, request: Request<'_>) -> Result<Self, Error> {
        if ![
            request.user,
            request.display_name,
            request.password_version,
            request.api_secret_version,
        ]
        .iter()
        .all(|s| valid(s))
        {
            return Err(Error::Invalid);
        }
        let manifest = import.manifest().map_err(|_| Error::Invalid)?;
        let Some(Value::Object(attributes)) = manifest.get("attributes") else {
            return Err(Error::Invalid);
        };
        let tenant = text(attributes, "codetether.tenant_id")?
            .ok_or(Error::Invalid)?
            .to_owned();
        let key = text(attributes, "codetether.operation_id")?
            .ok_or(Error::Invalid)?
            .to_owned();
        let payload = json::encode(&Value::Object(Object::from([
            ("realm_import".into(), Value::Object(manifest)),
            ("plan".into(), Value::String(request.plan.as_str().into())),
            (
                "display_name".into(),
                Value::String(request.display_name.into()),
            ),
            (
                "password_version".into(),
                Value::String(request.password_version.into()),
            ),
            (
                "api_secret_version".into(),
                Value::String(request.api_secret_version.into()),
            ),
        ])));
        Ok(Self {
            user: request.user.into(),
            tenant,
            realm: import.realm().into(),
            key,
            display_name: request.display_name.into(),
            plan: request.plan,
            payload,
        })
    }
    pub(super) fn params(&self) -> [Option<&str>; 5] {
        [
            Some(&self.user),
            Some(&self.tenant),
            Some(&self.realm),
            Some(&self.key),
            Some(&self.payload),
        ]
    }
}
fn admission(
    config: &Config,
    intent: &Intent,
    authorize: &mut impl FnMut() -> bool,
) -> Result<(bool, Object), Error> {
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let user=one(&mut c,"SELECT jsonb_build_object('tenant_id',tenant_id,'status',status) FROM users WHERE id=$1 FOR UPDATE",&[Some(&intent.user)])?.ok_or(Error::Forbidden)?;
    if !matches!(
        text(&user, "status")?,
        Some("active" | "pending_verification")
    ) {
        return Err(Error::Forbidden);
    }
    let existing = text(&user, "tenant_id")?;
    if existing.is_some_and(|id| id != intent.tenant) {
        return Err(Error::Conflict);
    }
    let mut inserted = if existing.is_none() {
        one(&mut c,"WITH added AS (INSERT INTO tenant_provisioning_operations(user_id,tenant_id,realm_name,operation_key,intent,phase) VALUES($1,$2,$3,$4,$5::jsonb,'realm_started') ON CONFLICT DO NOTHING RETURNING user_id) SELECT to_jsonb(added) FROM added",&intent.params())?.is_some()
    } else {
        false
    };
    let row=one(&mut c,"SELECT to_jsonb(o)-'intent' FROM tenant_provisioning_operations o WHERE user_id=$1 AND tenant_id=$2 AND realm_name=$3 AND operation_key=$4 AND intent=$5::jsonb FOR UPDATE",&intent.params())?.ok_or(Error::Conflict)?;
    if text(&row, "phase")? == Some("completed") && existing != Some(intent.tenant.as_str()) {
        return Err(Error::Conflict);
    }
    if text(&row, "phase")? == Some("ready") {
        one(&mut c, "WITH reserved AS (UPDATE tenant_provisioning_operations SET phase='realm_started',outcome=NULL,updated_at=clock_timestamp() WHERE user_id=$1 AND phase='ready' RETURNING user_id) SELECT to_jsonb(reserved) FROM reserved", &[Some(&intent.user)])?.ok_or(Error::Conflict)?;
        inserted = true;
    }
    let mut row = row;
    if inserted {
        row.insert("phase".into(), Value::String("realm_started".into()));
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok((inserted, row))
}
fn transition(
    config: &Config,
    intent: &Intent,
    from: &str,
    to: &str,
    outcome: &str,
) -> Result<(), Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut params = intent.params().to_vec();
    params.extend([Some(from), Some(to), Some(outcome)]);
    // An identical concurrent confirmation is harmless. Never move completed
    // work backwards or overwrite an explicit rejection during recovery.
    let row = one(
        &mut c,
        "WITH updated AS (UPDATE tenant_provisioning_operations SET phase=$7,outcome=$8,updated_at=clock_timestamp() WHERE user_id=$1 AND tenant_id=$2 AND realm_name=$3 AND operation_key=$4 AND intent=$5::jsonb AND phase IN ($6,$7) RETURNING user_id) SELECT to_jsonb(updated) FROM updated",
        &params,
    )?;
    if row.is_none() {
        return Err(Error::Conflict);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
fn realm_error(error: RealmError) -> Error {
    match error {
        RealmError::Invalid => Error::Invalid,
        RealmError::Forbidden => Error::Forbidden,
        RealmError::Conflict => Error::Conflict,
        RealmError::Rejected(_) => Error::Unavailable,
        RealmError::Unknown => Error::OutcomeUnknown,
    }
}
/// Initial calls reserve the write before I/O. Existing unresolved calls inspect
/// only; absence remains uncertain. The caller authorizes user, tenant and all
/// configured realm resources and supplies a current admin credential.
pub fn run(
    config: &Config,
    import: &Import,
    request: Request<'_>,
    client: &LocalClient,
    mut authorize: impl FnMut() -> bool,
) -> Result<Object, Error> {
    let intent = Intent::new(import, request)?;
    let (initial, row) = admission(config, &intent, &mut authorize)?;
    match text(&row, "phase")?.ok_or(Error::Unavailable)? {
        "completed" => return Ok(row),
        "rejected" => return Err(Error::Conflict),
        "realm_started" => {
            if initial {
                match import.send(client, &mut authorize) {
                    Ok(_) => transition(
                        config,
                        &intent,
                        "realm_started",
                        "realm_confirmed",
                        "accepted",
                    )?,
                    Err(error) => {
                        // Store explicit refusal, but never infer absence from
                        // transport errors or retry an unconfirmed reservation.
                        if matches!(error, RealmError::Forbidden) {
                            // send() returns Forbidden only before network I/O.
                            transition(config, &intent, "realm_started", "ready", "not_sent")?;
                        }
                        if matches!(error, RealmError::Conflict | RealmError::Rejected(_)) {
                            transition(
                                config,
                                &intent,
                                "realm_started",
                                "rejected",
                                "upstream_rejected",
                            )?;
                        }
                        return Err(realm_error(error));
                    }
                }
            } else {
                if import
                    .inspect(client, &mut authorize)
                    .map_err(realm_error)?
                    .is_none()
                {
                    return Err(Error::OutcomeUnknown);
                }
                transition(
                    config,
                    &intent,
                    "realm_started",
                    "realm_confirmed",
                    "observed",
                )?;
            }
        }
        "realm_confirmed" => (),
        _ => return Err(Error::Unavailable),
    }
    tenant_provision::create_and_link(
        config,
        tenant_provision::Intent {
            user: &intent.user,
            tenant: &intent.tenant,
            realm: &intent.realm,
            display_name: &intent.display_name,
            plan: intent.plan,
        },
        &mut authorize,
    )?;
    transition(
        config,
        &intent,
        "realm_confirmed",
        "completed",
        "database_linked",
    )?;
    // Recheck current identity/state before returning a stored result.
    admission(config, &intent, &mut authorize).map(|(_, row)| row)
}

/// Acquire a service-account credential and keep expiry coupled to every
/// authorization check in the durable workflow. No admin password grant.
pub fn run_service_account(
    config: &Config,
    import: &Import,
    request: Request<'_>,
    gateway: &LocalClient,
    account: crate::identity::keycloak_service_account::Account<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Object, Error> {
    use crate::identity::keycloak_service_account::{self, Error as TokenError};
    let token =
        keycloak_service_account::exchange(gateway, account, &mut authorize).map_err(|error| {
            match error {
                TokenError::Invalid => Error::Invalid,
                TokenError::Forbidden => Error::Forbidden,
                _ => Error::Unavailable,
            }
        })?;
    let client = token.client(gateway).map_err(|_| Error::Unavailable)?;
    run(config, import, request, &client, || {
        token.is_valid() && authorize()
    })
}
