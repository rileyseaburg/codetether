//! Tenant-scoped budget-policy configuration.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::{self, Value},
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/finops/policies";
fn payload(request: &Request) -> Result<String, ()> {
    if request.body.len() > 16384 {
        return Err(());
    }
    let Value::Object(mut fields) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    for (k, v) in fields.iter() {
        match k.as_str() {
            "name" => {
                if !matches!(v,Value::String(s) if !s.is_empty() && s.chars().count()<=100 && !s.chars().any(char::is_control))
                {
                    return Err(());
                }
            }
            "soft_limit_cents" | "hard_limit_cents" => match v {
                Value::Null => {}
                Value::Number(n) if n.as_str().parse::<i32>().is_ok_and(|n| n >= 0) => {}
                _ => return Err(()),
            },
            "scope" => {
                if !matches!(v,Value::String(s) if ["tenant","user","model","project"].contains(&s.as_str()))
                {
                    return Err(());
                }
            }
            "period" => {
                if !matches!(v,Value::String(s) if ["daily","weekly","monthly"].contains(&s.as_str()))
                {
                    return Err(());
                }
            }
            "action_on_soft" => {
                if !matches!(v,Value::String(s) if ["alert","alert+webhook"].contains(&s.as_str()))
                {
                    return Err(());
                }
            }
            "action_on_hard" => {
                if !matches!(v,Value::String(s) if ["alert","block","alert+block","throttle"].contains(&s.as_str()))
                {
                    return Err(());
                }
            }
            "scope_filter" | "webhook_url" => {
                if !matches!(v, Value::Null)
                    && !matches!(v,Value::String(s) if s.len()<=4096 && !s.chars().any(char::is_control))
                {
                    return Err(());
                }
            }
            _ => return Err(()),
        }
    }
    if !fields.contains_key("name")
        || !["soft_limit_cents", "hard_limit_cents"]
            .iter()
            .any(|k| matches!(fields.get(*k), Some(Value::Number(_))))
    {
        return Err(());
    }
    for (k, v) in [
        ("scope", "tenant"),
        ("period", "monthly"),
        ("action_on_soft", "alert"),
        ("action_on_hard", "alert"),
    ] {
        if !fields.contains_key(k) {
            fields.insert(k.into(), Value::String(v.into()));
        }
    }
    Ok(json::encode(&Value::Object(fields)))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let write = request.method == "POST";
    let (tenant, _) = match authorize(
        identity,
        &services,
        if write {
            "billing:write"
        } else {
            "billing:read"
        },
    ) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !matches!(request.method.as_str(), "GET" | "POST") {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET, POST".into()));
        return r;
    }
    if request.target.contains('?') || (!write && !request.body.is_empty()) {
        return failure(422, "invalid_policy_request");
    }
    let payload = if write {
        match payload(request) {
            Ok(v) => Some(v),
            Err(()) => return failure(422, "invalid_budget_policy"),
        }
    } else {
        None
    };
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let result = conn
            .query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if result.command != "SET" || result.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        let result = if let Some(payload) = payload {
            Value::Object(
                one(
                    &mut conn,
                    include_str!("../../sql/finops_policy_upsert.sql"),
                    &[Some(&tenant), Some(&payload)],
                )?
                .ok_or(Error::Unavailable)?,
            )
        } else {
            let mut row=one(&mut conn,"SELECT jsonb_build_object('rows',COALESCE(jsonb_agg(to_jsonb(q) ORDER BY created_at DESC,id DESC),'[]'::jsonb)) FROM (SELECT id,name,scope,scope_filter,period,soft_limit_cents,hard_limit_cents,action_on_soft,action_on_hard,webhook_url,is_active,last_evaluated_at,created_at FROM budget_policies WHERE tenant_id=$1) q",&[Some(&tenant)])?.ok_or(Error::Unavailable)?;
            row.remove("rows").ok_or(Error::Unavailable)?
        };
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(result)
    })();
    match result {
        Ok(v) => no_store(Response::json(if write { 201 } else { 200 }, &v)),
        Err(_) => failure(503, "budget_policies_unavailable"),
    }
}
