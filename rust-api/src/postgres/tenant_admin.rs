//! Legacy tenant administration contract, implemented directly in Rust.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};

pub fn matches(path: &str) -> bool {
    path == "/v1/tenants"
        || path
            .strip_prefix("/v1/tenants/")
            .is_some_and(|id| !id.is_empty() && !id.contains('/') && !matches!(id, "me" | "signup"))
}
const FIELDS: &str = "id,realm_name,display_name,plan,stripe_customer_id,stripe_subscription_id,created_at,updated_at";

fn authorize(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    list: bool,
    id: Option<&str>,
) -> Result<(), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let resource = Object::from([
        ("type".into(), Value::String("tenant_administration".into())),
        (
            "id".into(),
            id.map(|id| Value::String(id.into())).unwrap_or(Value::Null),
        ),
    ]);
    let input = build_input(
        &user,
        if list { "tenants:list" } else { "admin:access" },
        &resource,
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
fn pagination(request: &Request) -> Result<(u32, u32), Error> {
    let (mut limit, mut offset) = (100, 0);
    let mut seen = std::collections::BTreeSet::new();
    if let Some((_, query)) = request.target.split_once('?') {
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').ok_or(Error::Invalid)?;
            if !seen.insert(key) || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::Invalid);
            }
            match key {
                "limit" => limit = value.parse().map_err(|_| Error::Invalid)?,
                "offset" => offset = value.parse().map_err(|_| Error::Invalid)?,
                _ => return Err(Error::Invalid),
            }
        }
    }
    if !(1..=1000).contains(&limit) || offset > i32::MAX as u32 {
        return Err(Error::Invalid);
    }
    Ok((limit, offset))
}
fn patch(body: &[u8]) -> Result<[Option<String>; 2], Error> {
    if body.len() > 16384 {
        return Err(Error::Invalid);
    }
    let Value::Object(value) = json::parse(std::str::from_utf8(body).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    if value
        .keys()
        .any(|k| !matches!(k.as_str(), "display_name" | "plan"))
    {
        return Err(Error::Invalid);
    }
    let mut fields: [Option<String>; 2] = Default::default();
    for (i, key) in ["display_name", "plan"].into_iter().enumerate() {
        fields[i] = match value.get(key) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.len() <= 4096 && !s.chars().any(char::is_control) => {
                Some(s.clone())
            }
            _ => return Err(Error::Invalid),
        };
    }
    Ok(fields)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let list = request.path() == "/v1/tenants";
    let id = if list {
        None
    } else {
        request.path().strip_prefix("/v1/tenants/")
    };
    if let Err(e) = authorize(identity, &services, list, id) {
        return failed(e);
    }
    if !matches(request.path()) {
        return failure(404, "not_found");
    }
    if (list && request.method != "GET")
        || (!list && !matches!(request.method.as_str(), "GET" | "PATCH"))
    {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push((
            "Allow".into(),
            if list { "GET" } else { "GET, PATCH" }.into(),
        ));
        return r;
    }
    let result = (|| {
        if request.target.len() > 4096 {
            return Err(Error::Invalid);
        }
        let page = if list {
            Some(pagination(request)?)
        } else {
            if request.target.contains('?')
                || id.is_none_or(|id| {
                    id.len() > 255
                        || !id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                })
            {
                return Err(Error::Invalid);
            }
            None
        };
        let fields = if request.method == "PATCH" {
            patch(&request.body)?
        } else {
            if !request.body.is_empty() {
                return Err(Error::Invalid);
            }
            Default::default()
        };
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
            .map_err(|_| Error::Unavailable)?;
        let row = if let Some((limit, offset)) = page {
            one(
                &mut c,
                &format!(
                    "SELECT jsonb_build_object('tenants',COALESCE(jsonb_agg(to_jsonb(t)),'[]'::jsonb),'total',count(*),'limit',$1::integer,'offset',$2::integer) FROM (SELECT {FIELDS} FROM tenants ORDER BY created_at DESC,id LIMIT $1::integer OFFSET $2::integer) t"
                ),
                &[Some(&limit.to_string()), Some(&offset.to_string())],
            )?
        } else {
            // The row lock holds lookup and update together until the final policy check.
            let existing = one(
                &mut c,
                &format!(
                    "SELECT to_jsonb(t) FROM (SELECT {FIELDS} FROM tenants WHERE id=$1 FOR UPDATE) t"
                ),
                &[id],
            )?;
            if existing.is_none() {
                return Ok(None);
            }
            if fields.iter().any(Option::is_some) {
                one(
                    &mut c,
                    &format!(
                        "WITH changed AS (UPDATE tenants SET display_name=COALESCE($2,display_name),plan=COALESCE($3,plan),updated_at=NOW() WHERE id=$1 RETURNING {FIELDS}) SELECT to_jsonb(changed) FROM changed"
                    ),
                    &[id, fields[0].as_deref(), fields[1].as_deref()],
                )?
            } else {
                existing
            }
        };
        authorize(identity, &services, list, id)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(row)
    })();
    match result {
        Ok(Some(row)) => no_store(Response::json(200, &Value::Object(row))),
        Ok(None) => failure(404, "tenant_not_found"),
        Err(e) => failed(e),
    }
}
fn failed(error: Error) -> Response {
    match error {
        Error::Forbidden => failure(403, "tenant_administration_denied"),
        Error::Invalid => failure(422, "invalid_tenant_request"),
        Error::OutcomeUnknown => failure(503, "tenant_update_outcome_unknown"),
        _ => failure(503, "tenant_administration_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patch_only_accepts_public_mutable_fields() {
        assert_eq!(
            patch(br#"{"display_name":"Example","plan":"pro"}"#).unwrap(),
            [Some("Example".into()), Some("pro".into())]
        );
        assert_eq!(patch(br#"{"plan":null}"#).unwrap(), [None, None]);
        for body in [
            br#"{"realm_name":"other"}"#.as_slice(),
            br#"{"plan":3}"#.as_slice(),
            br#"{"display_name":"a\nb"}"#.as_slice(),
        ] {
            assert!(patch(body).is_err());
        }
    }
    #[test]
    fn leaves_signup_and_current_tenant_to_their_handlers() {
        for path in [
            "/v1/tenants/me",
            "/v1/tenants/signup",
            "/v1/tenants/a/b",
            "/v1/tenants/",
        ] {
            assert!(!matches(path));
        }
        assert!(matches("/v1/tenants"));
        assert!(matches("/v1/tenants/id"));
    }
}
