//! Refresh a durable session only after verifying the provider's new JWT.
use super::{
    Transaction,
    auth_logout::Config,
    conversation_runtime::Authenticate,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Header, Request, Response},
    identity::{jwt::UnverifiedToken, keycloak_refresh, keycloak_revocation},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier},
    sessions::{Session, SessionStore},
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/auth/refresh";
pub fn handle<A: Authenticate>(
    request: &Request,
    authentication: &A,
    services: Services<'_>,
    store: &SessionStore,
    config: &Config,
    now: &Timestamp,
) -> Response {
    let result = (|| {
        if request.method != "POST" {
            return Ok(failure(405, "method_not_allowed"));
        }
        if request.target != PATH || request.body.len() > 70000 {
            return Err(Error::Invalid);
        }
        let types = request.header_values("content-type").collect::<Vec<_>>();
        if types.len() != 1
            || !std::str::from_utf8(types[0]).is_ok_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
            })
        {
            return Err(Error::Invalid);
        }
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        if body.len() != 1 {
            return Err(Error::Invalid);
        }
        let refresh = text(&body, "refresh_token")?
            .filter(|s| !s.is_empty() && s.len() <= 65536 && !s.chars().any(char::is_control))
            .ok_or(Error::Invalid)?;
        let policy = Object::from([
            ("action".into(), Value::String("auth:refresh".into())),
            (
                "user".into(),
                Value::Object(Object::from([
                    ("user_id".into(), Value::String(String::new())),
                    ("roles".into(), Value::Array(vec![])),
                    ("auth_source".into(), Value::String("public".into())),
                ])),
            ),
            ("resource".into(), Value::Object(Object::new())),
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
        let ticket = match store.begin_refresh_token(refresh, now) {
            Ok(t) => t,
            Err(crate::sessions::Error::Conflict) => {
                return Ok(failure(401, "refresh_session_not_found"));
            }
            Err(_) => return Err(Error::Unavailable),
        };
        let Value::Object(mut fields) = ticket.session().public_value() else {
            return Err(Error::Unavailable);
        };
        let owner = text(&fields, "user_id")?.ok_or(Error::Invalid)?.to_owned();
        let tenant = text(&fields, "tenant_id")?
            .filter(|s| !s.is_empty())
            .ok_or(Error::Forbidden)?
            .to_owned();
        if text(&fields, "realm_name")? != Some(&config.realm) {
            return Err(Error::Forbidden);
        }
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='15s'")
            .map_err(|_| Error::Unavailable)?;
        if one(&mut c,"SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 AND status='active' FOR SHARE",&[Some(&owner),Some(&tenant)])?.is_none(){return Err(Error::Forbidden)}
        // A logout that already denied this session must not be bypassed by refresh.
        if super::keycloak_revocations::check(
            services.database,
            &super::keycloak_revocations::digest(ticket.session().access_token()),
        )
        .is_err()
        {
            return Err(Error::Forbidden);
        }
        let candidate = match keycloak_refresh::exchange(
            &config.gateway,
            keycloak_revocation::Client {
                realm: &config.realm,
                client_id: &config.client_id,
                secret: config.secret.as_deref(),
            },
            refresh,
            allowed,
        ) {
            Ok(v) => v,
            Err(keycloak_refresh::Error::Rejected(400 | 401)) => {
                return Ok(failure(401, "refresh_rejected"));
            }
            Err(_) => return Err(Error::Unavailable),
        };
        let access = candidate.access_token().map_err(|_| Error::Unavailable)?;
        let credential = Request {
            method: "GET".into(),
            target: "/v1/users/me".into(),
            headers: vec![Header {
                name: "authorization".into(),
                value: format!("Bearer {access}").into_bytes(),
            }],
            trailers: vec![],
            body: vec![],
        };
        let identity = authentication
            .authenticate(&credential)
            .map_err(|_| Error::Forbidden)?;
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        if text(&user, "auth_source")? != Some("keycloak")
            || text(&user, "user_id")? != Some(&owner)
            || text(&user, "tenant_id")? != Some(&tenant)
            || text(&user, "realm_name")? != Some(&config.realm)
        {
            return Err(Error::Forbidden);
        }
        // Claims are read only after the authentication provider verified this JWT.
        let parsed = UnverifiedToken::parse(access).map_err(|_| Error::Forbidden)?;
        let Some(Value::Number(exp)) = parsed.unverified_claims().get("exp") else {
            return Err(Error::Forbidden);
        };
        let jwt_exp = exp.as_str().parse::<u64>().map_err(|_| Error::Forbidden)?;
        let current = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?
            .as_secs();
        let expiry = jwt_exp.min(
            current
                + candidate
                    .remaining()
                    .map_err(|_| Error::Unavailable)?
                    .as_secs(),
        );
        if expiry <= current {
            return Err(Error::Forbidden);
        }
        let expiry = Timestamp::from_epoch_seconds(expiry as f64)
            .map_err(|_| Error::Unavailable)?
            .isoformat();
        fields.insert(
            "expires_at".into(),
            Value::String(expiry.trim_end_matches("+00:00").to_owned()),
        );
        for field in ["email", "username", "name", "roles"] {
            if let Some(value) = user.get(field) {
                fields.insert(field.into(), value.clone());
            }
        }
        fields.insert("access_token".into(), Value::String(access.into()));
        let rotated = candidate
            .refresh_token()
            .map_err(|_| Error::Unavailable)?
            .to_owned();
        fields.insert("refresh_token".into(), Value::String(rotated.clone()));
        fields.insert("last_activity".into(), Value::String(now.isoformat()));
        let updated =
            Session::from_stored(Value::Object(fields), now).map_err(|_| Error::Unavailable)?;
        if !allowed() || identity.verify().is_err() {
            return Err(Error::Forbidden);
        }
        if super::keycloak_revocations::check(
            services.database,
            &super::keycloak_revocations::digest(ticket.session().access_token()),
        )
        .is_err()
        {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle)?;
        match store.finish_refresh(ticket, &updated, now) {
            Ok(()) => (),
            Err(crate::sessions::Error::Conflict) => {
                return Ok(failure(409, "refresh_session_changed"));
            }
            Err(_) => return Err(Error::OutcomeUnknown),
        }
        let mut metadata = updated.public_value();
        if let Value::Object(fields) = &mut metadata {
            for (alias, source) in [
                ("userId", "user_id"),
                ("sessionId", "session_id"),
                ("expiresAt", "expires_at"),
            ] {
                if let Some(value) = fields.get(source).cloned() {
                    fields.insert(alias.into(), value);
                }
            }
        }
        let expiry = if let Value::Object(v) = &metadata {
            v.get("expires_at").cloned().ok_or(Error::Unavailable)?
        } else {
            return Err(Error::Unavailable);
        };
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("access_token".into(), Value::String(access.into())),
                ("accessToken".into(), Value::String(access.into())),
                ("refresh_token".into(), Value::String(rotated.clone())),
                ("refreshToken".into(), Value::String(rotated)),
                ("expires_at".into(), expiry.clone()),
                ("expiresAt".into(), expiry),
                ("session".into(), metadata),
            ])),
        )))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(422, "invalid_refresh"),
        Err(Error::Forbidden) => failure(403, "refresh_forbidden"),
        Err(_) => failure(503, "refresh_unavailable"),
    }
}
