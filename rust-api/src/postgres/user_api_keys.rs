//! Owner-scoped API key management. Raw keys leave the database only at creation.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub const PATH: &str = "/v1/users/api-keys";
pub fn recognizes(path: &str) -> bool {
    path == PATH || path.starts_with("/v1/users/api-keys/")
}
fn subject(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    action: &str,
) -> Result<(String, Option<String>), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input =
        build_input(&user, action, &Object::new(), services.roles).map_err(|_| Error::Forbidden)?;
    let Some(Value::Object(who)) = input.get("user") else {
        return Err(Error::Forbidden);
    };
    if action == "api_keys:write"
        && who.get("auth_source") == Some(&Value::String("api_key".into()))
    {
        return Err(Error::Forbidden);
    }
    let uid = text(who, "user_id")?
        .filter(|s| !s.is_empty() && s.len() <= 512)
        .ok_or(Error::Forbidden)?;
    let tenant = text(who, "tenant_id")?.filter(|s| !s.is_empty());
    let mut resource = Object::from([
        ("type".into(), Value::String("user_api_keys".into())),
        ("owner_id".into(), Value::String(uid.into())),
    ]);
    if let Some(tenant) = tenant {
        resource.insert("tenant_id".into(), Value::String(tenant.into()));
    }
    let input =
        build_input(&user, action, &resource, services.roles).map_err(|_| Error::Forbidden)?;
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
        let item = request.path().strip_prefix("/v1/users/api-keys/");
        let action = match (request.method.as_str(), item) {
            ("GET", None) => "api_keys:read",
            ("POST", None) => "api_keys:write",
            ("DELETE", Some(_)) => "api_keys:delete",
            _ => {
                let mut r = failure(405, "method_not_allowed");
                r.headers.push((
                    "Allow".into(),
                    if item.is_some() {
                        "DELETE"
                    } else {
                        "GET, POST"
                    }
                    .into(),
                ));
                return Ok(r);
            }
        };
        if request.target != request.path() || !recognizes(request.path()) {
            return Err(Error::Invalid);
        }
        let owner = subject(identity, &services, action)?;
        let creation = if action == "api_keys:write" {
            Some(parse(request)?)
        } else {
            if !request.body.is_empty() {
                return Err(Error::Invalid);
            }
            None
        };
        if item.is_some_and(|id| {
            id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        }) {
            return Err(Error::Invalid);
        }
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
            .map_err(|_| Error::Unavailable)?;
        if one(&mut c,"SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id IS NOT DISTINCT FROM $2 AND status='active' FOR SHARE",&[Some(&owner.0),owner.1.as_deref()])?.is_none(){return Ok(failure(404,"user_not_found"));}
        let body = if let Some((name, scopes, days)) = creation {
            let days = days.map(|n| n.to_string());
            let row=one(&mut c,"WITH credential AS MATERIALIZED (SELECT 'key_'||encode(gen_random_bytes(16),'hex') AS id,'ct_'||translate(rtrim(encode(gen_random_bytes(32),'base64'),'='),'+/','-_') AS raw), inserted AS (INSERT INTO api_keys(id,user_id,name,key_hash,key_prefix,scopes,expires_at) SELECT id,$1,$2,encode(digest(raw,'sha256'),'hex'),left(raw,11),ARRAY(SELECT jsonb_array_elements_text($3::jsonb)),CASE WHEN $4::int IS NULL THEN NULL ELSE clock_timestamp()+$4::int*interval '1 day' END FROM credential RETURNING id,name,key_prefix,scopes,created_at,expires_at) SELECT to_jsonb(inserted)||jsonb_build_object('key',credential.raw) FROM inserted JOIN credential USING(id)",&[Some(&owner.0),Some(&name),Some(&scopes),days.as_deref()])?.ok_or(Error::Unavailable)?;
            Value::Object(row)
        } else if let Some(id) = item {
            if one(&mut c,"WITH revoked AS (UPDATE api_keys SET status='revoked' WHERE id=$1 AND user_id=$2 RETURNING id) SELECT jsonb_build_object('id',id) FROM revoked",&[Some(id),Some(&owner.0)])?.is_none(){return Ok(failure(404,"API key not found"));}
            Value::Object(Object::from([(
                "message".into(),
                Value::String("API key revoked".into()),
            )]))
        } else {
            Value::Array(rows(&mut c,"SELECT to_jsonb(k) FROM (SELECT id,name,key_prefix,scopes,status,created_at,expires_at,last_used_at FROM api_keys WHERE user_id=$1 ORDER BY created_at DESC,id) k",&[Some(&owner.0)])?.into_iter().map(Value::Object).collect())
        };
        if subject(identity, &services, action)? != owner {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(no_store(Response::json(200, &body)))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(422, "invalid_api_key_request"),
        Err(Error::Forbidden) => failure(403, "api_key_management_forbidden"),
        Err(Error::OutcomeUnknown) => failure(503, "api_key_operation_outcome_unknown"),
        Err(_) => failure(503, "api_key_management_unavailable"),
    }
}
fn parse(request: &Request) -> Result<(String, String, Option<u32>), Error> {
    let types = request.header_values("content-type").collect::<Vec<_>>();
    if request.body.len() > 16384
        || types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return Err(Error::Invalid);
    }
    let Value::Object(o) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    if o.iter()
        .any(|(k, _)| !matches!(k.as_str(), "name" | "scopes" | "expires_in_days"))
    {
        return Err(Error::Invalid);
    }
    let name = text(&o, "name")?
        .filter(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or(Error::Invalid)?;
    let default = vec![
        Value::String("tasks:read".into()),
        Value::String("tasks:write".into()),
    ];
    let scopes = match o.get("scopes") {
        None | Some(Value::Null) => &default,
        Some(Value::Array(s)) if s.is_empty() => &default,
        Some(Value::Array(s)) => s,
        _ => return Err(Error::Invalid),
    };
    if scopes.len()>64 || scopes.iter().any(|v|!matches!(v,Value::String(s) if s.len()<=128 && s.split_once(':').is_some_and(|(a,b)|!a.is_empty()&&!b.is_empty()) && s.bytes().all(|b|b.is_ascii_alphanumeric()||b"_:*-".contains(&b)))){return Err(Error::Invalid);}
    let days = match o.get("expires_in_days") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => Some(
            n.as_str()
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0 && *n <= 36500)
                .ok_or(Error::Invalid)?,
        ),
        _ => return Err(Error::Invalid),
    };
    Ok((
        name.into(),
        json::encode(&Value::Array(scopes.clone())),
        days,
    ))
}
