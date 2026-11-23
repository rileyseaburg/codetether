//! Global admin directories with explicit non-secret projections.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub const USERS: &str = "/v1/admin/users";
pub const TENANTS: &str = "/v1/admin/tenants";
struct Query {
    first: Option<String>,
    second: Option<String>,
    limit: u32,
    offset: u32,
}
impl Query {
    fn parse(request: &Request) -> Result<Self, Error> {
        if !request.body.is_empty() || request.target.len() > 4096 {
            return Err(Error::Invalid);
        }
        let users = request.path() == USERS;
        let mut query = Self {
            first: None,
            second: None,
            limit: 50,
            offset: 0,
        };
        let mut seen = std::collections::BTreeSet::new();
        if let Some((_, tail)) = request.target.split_once('?') {
            for item in tail.split('&') {
                let (key, value) = item.split_once('=').ok_or(Error::Invalid)?;
                let decode = crate::conversations::session_listing_http::decode;
                let key = decode(key).ok_or(Error::Invalid)?;
                let value = decode(value).ok_or(Error::Invalid)?;
                if !seen.insert(key.clone())
                    || value.len() > 128
                    || value.chars().any(char::is_control)
                {
                    return Err(Error::Invalid);
                }
                match key.as_str() {
                    "limit" => query.limit = value.parse().map_err(|_| Error::Invalid)?,
                    "offset" => query.offset = value.parse().map_err(|_| Error::Invalid)?,
                    "status" if users => query.first = (!value.is_empty()).then_some(value),
                    "tier" if users => query.second = (!value.is_empty()).then_some(value),
                    "plan" if !users => query.first = (!value.is_empty()).then_some(value),
                    "has_k8s" if !users => {
                        query.second = Some(match value.as_str() {
                            "true" | "1" => "true".into(),
                            "false" | "0" => "false".into(),
                            _ => return Err(Error::Invalid),
                        })
                    }
                    _ => return Err(Error::Invalid),
                }
            }
        }
        if !(1..=500).contains(&query.limit) || query.offset > 1_000_000 {
            return Err(Error::Invalid);
        }
        Ok(query)
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let allowed = authorize(identity, &services);
    if let Err(error) = allowed {
        return failure(
            if error == Error::Forbidden { 403 } else { 503 },
            "admin_directory_denied",
        );
    }
    if !matches!(request.path(), USERS | TENANTS) {
        return failure(404, "not_found");
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    let query = match Query::parse(request) {
        Ok(q) => q,
        Err(_) => return failure(422, "invalid_directory_query"),
    };
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        if c.batch("SET TRANSACTION READ ONLY; SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
            .map_err(|_| Error::Unavailable)?
            != Transaction::InTransaction
        {
            return Err(Error::Unavailable);
        }
        let sql = if request.path() == USERS {
            include_str!("../../sql/admin_users.sql")
        } else {
            include_str!("../../sql/admin_tenants.sql")
        };
        let row = one(
            &mut c,
            sql,
            &[
                query.first.as_deref(),
                query.second.as_deref(),
                Some(&query.limit.to_string()),
                Some(&query.offset.to_string()),
            ],
        )?
        .ok_or(Error::Unavailable)?;
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(Value::Object(row))
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(_) => failure(503, "admin_directory_unavailable"),
    }
}

pub(super) fn authorize(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
) -> Result<(), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(
        &user,
        "admin:access",
        &Object::from([
            ("type".into(), Value::String("admin_directory".into())),
            ("tenant_id".into(), Value::Null),
        ]),
        services.roles,
    )
    .map_err(|_| Error::Forbidden)?;
    if services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        Ok(())
    } else {
        Err(Error::Forbidden)
    }
}
