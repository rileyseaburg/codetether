//! Authorized manual prepaid credit grants.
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
pub const PATH: &str = "/v1/token-billing/credits";
fn input(request: &Request) -> Result<String, ()> {
    if request.target.contains('?') || request.body.len() > 4096 {
        return Err(());
    }
    let Value::Object(fields) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    if fields.keys().any(|k| k != "amount_cents") {
        return Err(());
    }
    let Some(Value::Number(n)) = fields.get("amount_cents") else {
        return Err(());
    };
    let amount = n.as_str().parse::<i32>().map_err(|_| ())?;
    if amount < 100 {
        return Err(());
    }
    Ok(amount.to_string())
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
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let amount = match input(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_credits"),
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
            "WITH updated AS (UPDATE tenants SET token_balance_micro_cents=COALESCE(token_balance_micro_cents,0)+$2::bigint*10000, tokens_as_of=NOW() WHERE id=$1 RETURNING token_balance_micro_cents) SELECT jsonb_build_object('new_balance_dollars',token_balance_micro_cents::numeric/1000000) FROM updated",
            &[Some(&tenant), Some(&amount)],
        )?
        .ok_or(Error::Unavailable)?;
        let value = Value::Object(row);
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(_) => failure(503, "credits_unavailable"),
    }
}
