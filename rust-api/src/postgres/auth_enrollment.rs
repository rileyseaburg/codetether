//! Persist a code-exchange login after token binding and active-account checks.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    keycloak_auth::KeycloakAuthentication,
    loop_http::Services,
};
use crate::{
    identity::{jwt::UnverifiedToken, keycloak_code},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier},
    sessions::{Session, SessionStore},
    timestamp::Timestamp,
};
/// `client_id` and `nonce` must be obtained from the consumed browser transaction,
/// never directly from the callback query. Returns a secret-bearing session.
/// This enrolls an existing active account; account provisioning is separate.
pub fn enroll(
    authentication: &KeycloakAuthentication,
    response: &keycloak_code::Response,
    client_id: &str,
    nonce: &str,
    services: Services<'_>,
    store: &SessionStore,
) -> Result<Session, Error> {
    let identity = authentication
        .authenticate_login(response, client_id, nonce)
        .map_err(|_| Error::Forbidden)?;
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let owner = text(&user, "user_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let tenant = text(&user, "tenant_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let policy = Object::from([
        ("action".into(), Value::String("auth:login".into())),
        ("user".into(), Value::Object(user.clone())),
        (
            "resource".into(),
            Value::Object(Object::from([
                ("user_id".into(), Value::String(owner.into())),
                ("tenant_id".into(), Value::String(tenant.into())),
            ])),
        ),
    ]);
    let allowed = || {
        services
            .opa
            .evaluate(Rule::Access, &policy)
            .unwrap_or(false)
    };
    if !allowed() {
        return Err(Error::Forbidden);
    }
    let mut connection = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    connection
        .batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?;
    let row = one(&mut connection,
        "SELECT jsonb_build_object('session_id',gen_random_uuid()::text) FROM users u JOIN tenants t ON t.id=u.tenant_id WHERE u.id=$1 AND u.tenant_id=$2 AND u.status='active' AND t.realm_name=$3 FOR SHARE OF u,t",
        &[Some(owner), Some(tenant), text(&user, "realm_name")?])?.ok_or(Error::Forbidden)?;
    let id = text(&row, "session_id")?.ok_or(Error::Unavailable)?;
    let access = response
        .tokens()
        .access_token()
        .map_err(|_| Error::Forbidden)?;
    // This exact token has already passed the configured signature and claims verifier.
    let parsed = UnverifiedToken::parse(access).map_err(|_| Error::Forbidden)?;
    let Some(Value::Number(exp)) = parsed.unverified_claims().get("exp") else {
        return Err(Error::Forbidden);
    };
    let current = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Error::Unavailable)?
        .as_secs();
    let expiry = exp
        .as_str()
        .parse::<u64>()
        .map_err(|_| Error::Forbidden)?
        .min(
            current
                .checked_add(
                    response
                        .tokens()
                        .remaining()
                        .map_err(|_| Error::Forbidden)?
                        .as_secs(),
                )
                .ok_or(Error::Unavailable)?,
        );
    if expiry <= current {
        return Err(Error::Forbidden);
    }
    let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
    let mut fields = Object::new();
    for key in [
        "user_id",
        "tenant_id",
        "realm_name",
        "email",
        "username",
        "name",
        "roles",
    ] {
        fields.insert(key.into(), user.get(key).ok_or(Error::Forbidden)?.clone());
    }
    fields.insert("session_id".into(), Value::String(id.into()));
    fields.insert("access_token".into(), Value::String(access.into()));
    fields.insert(
        "refresh_token".into(),
        Value::String(
            response
                .tokens()
                .refresh_token()
                .map_err(|_| Error::Forbidden)?
                .into(),
        ),
    );
    fields.insert(
        "expires_at".into(),
        Value::String(
            Timestamp::from_epoch_seconds(expiry as f64)
                .map_err(|_| Error::Unavailable)?
                .isoformat()
                .trim_end_matches("+00:00")
                .into(),
        ),
    );
    let session =
        Session::from_stored(Value::Object(fields), &now).map_err(|_| Error::Unavailable)?;
    if !allowed() || identity.verify().is_err() {
        return Err(Error::Forbidden);
    }
    // Keep the account row locked through the Redis write. These stores do not
    // share a transaction; any write/commit uncertainty is surfaced, never retried.
    match store.create(
        &session,
        &Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?,
    ) {
        Ok(()) => (),
        Err(crate::sessions::Error::Conflict) => return Err(Error::Conflict),
        Err(_) => return Err(Error::OutcomeUnknown),
    }
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(session)
}
