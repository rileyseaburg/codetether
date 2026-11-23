//! Tenant-scoped objectives, key results and run records. Runs do not dispatch work.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub const PATH: &str = "/v1/okr";
pub fn recognizes(path: &str) -> bool {
    path == PATH || path.starts_with("/v1/okr/")
}
const STATUSES: &[&str] = &["draft", "approved", "running", "completed", "denied"];
const PROJECTION: &str = "jsonb_build_object('id',o.id,'objective',o.objective,'status',o.status,'created_at',o.created_at,'updated_at',o.updated_at,'key_results',COALESCE((SELECT jsonb_agg(jsonb_build_object('id',k.id,'description',k.description,'progress',k.progress,'status',k.status) ORDER BY k.created_at,k.id) FROM okr_key_results k WHERE k.okr_id=o.id),'[]'::jsonb),'run_id',(SELECT r.id FROM okr_runs r WHERE r.okr_id=o.id ORDER BY r.created_at DESC,r.id DESC LIMIT 1))";
fn owner(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    write: bool,
) -> Result<(String, String), Error> {
    let context = identity.verify().map_err(|_| Error::Forbidden)?;
    let string = |key| match context.get(key) {
        Some(Value::String(v)) if !v.is_empty() && v.len() <= 1024 => Ok(v.clone()),
        _ => Err(Error::Forbidden),
    };
    let tenant = string("tenant_id")?;
    let user = string("user_id")?;
    let resource = Object::from([("tenant_id".into(), Value::String(tenant.clone()))]);
    let input = build_input(
        &context,
        if write { "okr:write" } else { "okr:read" },
        &resource,
        services.roles,
    )
    .map_err(|_| Error::Forbidden)?;
    if !services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::Forbidden);
    }
    Ok((tenant, user))
}
fn object(request: &Request) -> Result<Object, Error> {
    if request.body.len() > 16384 {
        return Err(Error::Invalid);
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return Err(Error::Invalid);
    }
    match json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?
    {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Invalid),
    }
}
fn patch(request: &Request, create: bool) -> Result<(Option<String>, Option<String>), Error> {
    let body = object(request)?;
    if body
        .keys()
        .any(|k| !matches!(k.as_str(), "objective" | "status"))
        || (create && body.contains_key("status"))
    {
        return Err(Error::Invalid);
    }
    let get = |key| match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => Err(Error::Invalid),
    };
    let objective = get("objective")?;
    let status = get("status")?;
    if (create && objective.is_none())
        || objective
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.chars().count() > 2000)
        || status
            .as_ref()
            .is_some_and(|s| !STATUSES.contains(&s.as_str()))
    {
        return Err(Error::Invalid);
    }
    Ok((objective, status))
}
fn uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
fn projection(c: &mut Session, tenant: &str, id: &str) -> Result<Object, Error> {
    one(
        c,
        &format!("SELECT {PROJECTION} FROM okrs o WHERE o.tenant_id=$1 AND o.id=$2::uuid"),
        &[Some(tenant), Some(id)],
    )?
    .ok_or(Error::Conflict)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let result = (|| -> Result<Response, Error> {
        let write = matches!(request.method.as_str(), "POST" | "PUT" | "DELETE");
        let who = owner(identity, &services, write)?;
        if !matches!(request.method.as_str(), "GET" | "POST" | "PUT" | "DELETE") {
            return Ok(failure(405, "method_not_allowed"));
        }
        let path = request.path();
        let rest = path.strip_prefix(PATH).ok_or(Error::Invalid)?;
        let (id, runs) = if rest.is_empty() || rest == "/stats" {
            (None, false)
        } else {
            let rest = rest.strip_prefix('/').ok_or(Error::Invalid)?;
            let (id, runs) = rest
                .strip_suffix("/runs")
                .map(|id| (id, true))
                .unwrap_or((rest, false));
            if !uuid(id) {
                return Err(Error::Invalid);
            }
            (Some(id), runs)
        };
        let collection = rest.is_empty();
        let stats = rest == "/stats";
        if (stats && request.method != "GET")
            || (collection && !matches!(request.method.as_str(), "GET" | "POST"))
            || (runs && !matches!(request.method.as_str(), "GET" | "POST"))
            || (id.is_some() && !runs && request.method == "POST")
        {
            return Ok(failure(405, "method_not_allowed"));
        }
        let mut filter = None;
        let mut limit = 100u32;
        let mut offset = 0u32;
        if let Some((_, query)) = request.target.split_once('?') {
            if !collection || request.method != "GET" || query.len() > 4096 {
                return Err(Error::Invalid);
            }
            let mut seen = std::collections::BTreeSet::new();
            for pair in query.split('&') {
                let (key, value) = pair.split_once('=').ok_or(Error::Invalid)?;
                if !seen.insert(key) {
                    return Err(Error::Invalid);
                }
                let value = crate::conversations::session_listing_http::decode(value)
                    .ok_or(Error::Invalid)?;
                match key {
                    "status" if STATUSES.contains(&value.as_str()) => filter = Some(value),
                    "limit" => limit = value.parse().map_err(|_| Error::Invalid)?,
                    "offset" => offset = value.parse().map_err(|_| Error::Invalid)?,
                    _ => return Err(Error::Invalid),
                }
            }
        }
        if !(1..=500).contains(&limit) || offset > 1_000_000 {
            return Err(Error::Invalid);
        }
        let changes = if (collection && request.method == "POST") || request.method == "PUT" {
            patch(request, collection)?
        } else {
            if !request.body.is_empty() {
                return Err(Error::Invalid);
            }
            (None, None)
        };
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
            .map_err(|_| Error::Unavailable)?;
        one(
            &mut c,
            "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
            &[Some(&who.0)],
        )?;
        let existing = if let Some(id) = id {
            let row = one(
                &mut c,
                "SELECT to_jsonb(o) FROM okrs o WHERE tenant_id=$1 AND id=$2::uuid FOR UPDATE",
                &[Some(&who.0), Some(id)],
            )?;
            if row.is_none() {
                return Ok(failure(404, "okr_not_found"));
            }
            row
        } else {
            None
        };
        let mut status_code = 200;
        let value = if stats {
            Value::Object(one(&mut c,"SELECT jsonb_build_object('total',COALESCE(sum(n),0),'by_status',COALESCE(jsonb_object_agg(status,n),'{}'::jsonb),'completion_rate',COALESCE(sum(n) FILTER (WHERE status='completed'),0)::numeric / NULLIF(sum(n),0)) FROM (SELECT status,count(*) n FROM okrs WHERE tenant_id=$1 GROUP BY status) s",&[Some(&who.0)])?.ok_or(Error::Unavailable)?)
        } else if collection && request.method == "GET" {
            let row=one(&mut c,&format!("SELECT jsonb_build_object('items',COALESCE(jsonb_agg(s.data),'[]'::jsonb)) FROM (SELECT {PROJECTION} AS data FROM okrs o WHERE o.tenant_id=$1 AND ($2::text IS NULL OR o.status=$2) ORDER BY o.created_at DESC,o.id DESC LIMIT $3::int OFFSET $4::int) s"),&[Some(&who.0),filter.as_deref(),Some(&limit.to_string()),Some(&offset.to_string())])?.ok_or(Error::Unavailable)?;
            row.get("items").cloned().ok_or(Error::Unavailable)?
        } else if collection {
            let row=one(&mut c,"WITH changed AS (INSERT INTO okrs(tenant_id,user_id,objective,status) VALUES($1,$2,$3,'draft') RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&who.0),Some(&who.1),changes.0.as_deref()])?.ok_or(Error::Unavailable)?;
            let Some(Value::String(id)) = row.get("id") else {
                return Err(Error::Unavailable);
            };
            status_code = 201;
            Value::Object(projection(&mut c, &who.0, id)?)
        } else {
            let id = id.ok_or(Error::Invalid)?;
            if runs && request.method == "GET" {
                let row=one(&mut c,"SELECT jsonb_build_object('items',COALESCE(jsonb_agg(jsonb_build_object('id',r.id,'okr_id',r.okr_id,'status',r.status,'started_at',r.started_at,'completed_at',r.completed_at,'error',r.error) ORDER BY r.created_at DESC,r.id DESC),'[]'::jsonb)) FROM okr_runs r JOIN okrs o ON o.id=r.okr_id WHERE o.id=$2::uuid AND o.tenant_id=$1",&[Some(&who.0),Some(id)])?.ok_or(Error::Unavailable)?;
                row.get("items").cloned().ok_or(Error::Unavailable)?
            } else if runs {
                if !existing.as_ref().and_then(|o| o.get("status")).is_some_and(
                    |s| matches!(s,Value::String(v) if matches!(v.as_str(),"approved"|"running")),
                ) {
                    return Err(Error::Conflict);
                }
                let row=one(&mut c,"WITH changed AS (INSERT INTO okr_runs(okr_id,status,started_at) SELECT id,'running',now() FROM okrs WHERE id=$2::uuid AND tenant_id=$1 RETURNING id,okr_id,status,started_at,completed_at,error) SELECT to_jsonb(changed) FROM changed",&[Some(&who.0),Some(id)])?.ok_or(Error::Conflict)?;
                one(&mut c,"WITH changed AS (UPDATE okrs SET status='running',updated_at=now() WHERE id=$2::uuid AND tenant_id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&who.0),Some(id)])?.ok_or(Error::Conflict)?;
                status_code = 201;
                Value::Object(row)
            } else if request.method == "DELETE" {
                one(&mut c,"WITH changed AS (DELETE FROM okrs WHERE tenant_id=$1 AND id=$2::uuid RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&who.0),Some(id)])?.ok_or(Error::Conflict)?;
                Value::Object(Object::from([(
                    "status".into(),
                    Value::String("deleted".into()),
                )]))
            } else {
                if request.method == "PUT" && (changes.0.is_some() || changes.1.is_some()) {
                    one(&mut c,"WITH changed AS (UPDATE okrs SET objective=COALESCE($3,objective),status=COALESCE($4,status),updated_at=now() WHERE tenant_id=$1 AND id=$2::uuid RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&who.0),Some(id),changes.0.as_deref(),changes.1.as_deref()])?.ok_or(Error::Conflict)?;
                }
                Value::Object(projection(&mut c, &who.0, id)?)
            }
        };
        if owner(identity, &services, write)? != who {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(no_store(Response::json(status_code, &value)))
    })();
    match result {
        Ok(response) => response,
        Err(Error::Forbidden) => failure(403, "okr_forbidden"),
        Err(Error::Invalid) => failure(422, "invalid_okr_request"),
        Err(Error::Conflict) => failure(409, "okr_conflict"),
        Err(Error::OutcomeUnknown) => failure(503, "okr_commit_unknown"),
        Err(_) => failure(503, "okr_unavailable"),
    }
}
