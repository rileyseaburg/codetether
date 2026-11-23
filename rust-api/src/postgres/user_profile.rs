//! Current user's durable profile, with an explicit projection and live authority.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/users/me";

fn subject(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
) -> Result<(String, Option<String>), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(&user, "users:profile", &Object::new(), services.roles)
        .map_err(|_| Error::Forbidden)?;
    let Some(Value::Object(who)) = input.get("user") else {
        return Err(Error::Forbidden);
    };
    let uid = text(who, "user_id")?
        .filter(|s| !s.is_empty() && s.len() <= 512)
        .ok_or(Error::Forbidden)?;
    let tenant = text(who, "tenant_id")?.filter(|s| !s.is_empty());
    let mut resource = Object::from([
        ("type".into(), Value::String("user_profile".into())),
        ("owner_id".into(), Value::String(uid.into())),
    ]);
    if let Some(tenant) = tenant {
        resource.insert("tenant_id".into(), Value::String(tenant.into()));
    }
    let input = build_input(&user, "users:profile", &resource, services.roles)
        .map_err(|_| Error::Forbidden)?;
    if !services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::Forbidden);
    }
    Ok((uid.into(), tenant.map(str::to_owned)))
}

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let result = (|| {
        let owner = subject(identity, &services)?;
        if request.method != "GET" {
            return Ok(method_not_allowed());
        }
        if request.target != PATH || !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
            .map_err(|_| Error::Unavailable)?;
        let row = one(
            &mut c,
            "SELECT to_jsonb(p) FROM (SELECT id,email,first_name,last_name,status,COALESCE(email_verified,false) AS email_verified,tasks_used_this_month,tasks_limit,created_at FROM users WHERE id=$1 AND tenant_id IS NOT DISTINCT FROM $2 AND status='active' FOR SHARE) p",
            &[Some(&owner.0), owner.1.as_deref()],
        )?;
        if subject(identity, &services)? != owner {
            return Err(Error::Forbidden);
        }
        let Some(mut row) = row else {
            return Ok(failure(404, "user_not_found"));
        };
        let created = match row.get("created_at") {
            None | Some(Value::Null) => String::new(),
            Some(value) => Timestamp::from_value(value)
                .map_err(|_| Error::Unavailable)?
                .isoformat(),
        };
        row.insert("created_at".into(), Value::String(created));
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok(no_store(Response::json(200, &Value::Object(row))))
    })();
    match result {
        Ok(response) => response,
        Err(Error::Forbidden) => failure(403, "profile_forbidden"),
        Err(Error::Invalid) => failure(422, "invalid_profile_request"),
        Err(_) => failure(503, "profile_unavailable"),
    }
}
fn method_not_allowed() -> Response {
    let mut r = failure(405, "method_not_allowed");
    r.headers.push(("Allow".into(), "GET".into()));
    r
}
