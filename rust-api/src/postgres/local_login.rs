//! Public local-account login and live verification of self-issued access tokens.
use super::{
    Transaction,
    execution_claim::Error,
    execution_rest::{failure, no_store},
    usage::Config,
};
use crate::{
    http::{Request, Response},
    identity::local_tokens::{self, Claims, Tokens},
    json::{self, Object, Value},
    policy::{Opa, Rule, access::IdentityVerifier},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/users/login";
pub fn from_env(request: &Request, database: &Config, opa: &Opa) -> Response {
    match Tokens::from_env() {
        Ok(Some(tokens)) => handle(request, database, opa, &tokens),
        _ => failure(503, "local_login_not_configured"),
    }
}
pub fn handle(request: &Request, database: &Config, opa: &Opa, tokens: &Tokens) -> Response {
    let result = (|| {
        if request.target != PATH {
            return Ok(failure(404, "not_found"));
        }
        if request.method != "POST" {
            let mut r = failure(405, "method_not_allowed");
            r.headers.push(("Allow".into(), "POST".into()));
            return Ok(r);
        }
        let types = request.header_values("content-type").collect::<Vec<_>>();
        if request.body.len() > 16384
            || types.len() != 1
            || !std::str::from_utf8(types[0]).is_ok_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
            })
        {
            return Ok(failure(422, "invalid_login_request"));
        }
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        let (Some(Value::String(email)), Some(Value::String(password))) =
            (body.get("email"), body.get("password"))
        else {
            return Err(Error::Invalid);
        };
        if body.len() != 2 {
            return Err(Error::Invalid);
        }
        let user = super::local_password::verify(database, email, password, || {
            let input = Object::from([
                ("action".into(), Value::String("auth:login".into())),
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
            opa.evaluate(Rule::Access, &input).unwrap_or(false)
        })?;
        let (Some(Value::String(id)), Some(Value::String(email))) =
            (user.get("id"), user.get("email"))
        else {
            return Err(Error::Unavailable);
        };
        let (token, expires) = tokens
            .issue(
                id,
                email,
                local_tokens::now().map_err(|_| Error::Unavailable)?,
            )
            .map_err(|_| Error::Unavailable)?;
        let expires = Timestamp::from_epoch_seconds(expires as f64)
            .map_err(|_| Error::Unavailable)?
            .isoformat();
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("access_token".into(), Value::String(token)),
                ("token_type".into(), Value::String("bearer".into())),
                ("expires_at".into(), Value::String(expires)),
                ("user".into(), Value::Object(user)),
            ])),
        )))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(401, "Invalid email or password"),
        Err(Error::Forbidden) => failure(403, "login_denied"),
        Err(_) => failure(503, "login_unavailable"),
    }
}

pub struct AuthenticatedLocal {
    database: Config,
    claims: Claims,
    tenant: Value,
}
impl AuthenticatedLocal {
    pub fn authenticate(database: Config, raw: &str, tokens: &Tokens) -> Result<Self, AccessError> {
        let claims = tokens
            .verify(
                raw,
                local_tokens::now().map_err(|_| AccessError::Unavailable)?,
            )
            .map_err(|_| AccessError::Unauthenticated)?;
        let context = lookup(&database, &claims)?;
        let tenant = context
            .get("tenant_id")
            .cloned()
            .ok_or(AccessError::Unavailable)?;
        Ok(Self {
            database,
            claims,
            tenant,
        })
    }
}
impl IdentityVerifier for AuthenticatedLocal {
    fn verify(&self) -> Result<Object, AccessError> {
        let context = lookup(&self.database, &self.claims)?;
        if context.get("tenant_id") != Some(&self.tenant) {
            return Err(AccessError::Unauthenticated);
        }
        Ok(context)
    }
}
fn lookup(database: &Config, claims: &Claims) -> Result<Object, AccessError> {
    if local_tokens::now().map_err(|_| AccessError::Unavailable)? >= claims.expires {
        return Err(AccessError::Unauthenticated);
    }
    let mut c = database.connect().map_err(|_| AccessError::Unavailable)?;
    let result=c.query("SELECT jsonb_build_object('user_id',id,'email',email,'tenant_id',tenant_id,'auth_source','self-service','roles','[]'::jsonb,'scopes','[]'::jsonb) FROM users WHERE id=$1 AND status='active'",&[Some(&claims.subject)]).map_err(|_|AccessError::Unavailable)?;
    if result.transaction != Transaction::Idle
        || result.columns.len() != 1
        || !result.command.starts_with("SELECT ")
    {
        return Err(AccessError::Unavailable);
    }
    let [row] = result.rows.as_slice() else {
        return Err(AccessError::Unauthenticated);
    };
    let [Some(raw)] = row.as_slice() else {
        return Err(AccessError::Unavailable);
    };
    let Value::Object(context) = json::parse(raw).map_err(|_| AccessError::Unavailable)? else {
        return Err(AccessError::Unavailable);
    };
    Ok(context)
}
