//! Authorized tenant spending-limit updates.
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
pub const PATH: &str = "/v1/token-billing/config/spending-limit";
fn input(request: &Request) -> Result<(Option<String>, Option<String>), ()> {
    if request.target.contains('?') || request.body.len() > 4096 {
        return Err(());
    }
    let Value::Object(fields) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    if fields
        .keys()
        .any(|k| k != "monthly_limit_cents" && k != "monthly_alert_cents")
    {
        return Err(());
    }
    let amount = |key: &str| -> Result<Option<String>, ()> {
        match fields.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(v)) => {
                let value = v.as_str().parse::<i32>().map_err(|_| ())?;
                if value < 0 {
                    return Err(());
                }
                Ok(Some(value.to_string()))
            }
            _ => Err(()),
        }
    };
    Ok((
        amount("monthly_limit_cents")?,
        amount("monthly_alert_cents")?,
    ))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "billing:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "PUT" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "PUT".into()));
        return r;
    }
    let (limit, alert) = match input(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_spending_limit"),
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
        let row = one(
            &mut conn,
            "WITH updated AS (UPDATE tenants SET monthly_spend_limit_cents=$2::integer, monthly_spend_alert_cents=$3::integer WHERE id=$1 RETURNING monthly_spend_limit_cents) SELECT jsonb_build_object('status','ok','monthly_limit_dollars',monthly_spend_limit_cents::numeric/100) FROM updated",
            &[Some(&tenant), limit.as_deref(), alert.as_deref()],
        )?
        .ok_or(Error::Unavailable)?;
        let value = Value::Object(row);
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(_) => failure(503, "spending_limit_unavailable"),
    }
}
