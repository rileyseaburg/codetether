//! Authorized global model-price upserts.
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
struct Pricing {
    provider: String,
    model: String,
    costs: Vec<Option<String>>,
}
fn input(request: &Request) -> Result<Pricing, ()> {
    if request.target.contains('?') || request.body.len() > 8192 {
        return Err(());
    }
    let Value::Object(fields) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    let keys = [
        "input_cost_per_m",
        "output_cost_per_m",
        "cache_read_cost_per_m",
        "cache_write_cost_per_m",
        "reasoning_cost_per_m",
    ];
    if fields
        .keys()
        .any(|k| k != "provider" && k != "model" && !keys.contains(&k.as_str()))
    {
        return Err(());
    }
    let name = |key: &str| match fields.get(key) {
        Some(Value::String(s))
            if !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control) =>
        {
            Ok(s.clone())
        }
        _ => Err(()),
    };
    let mut costs = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        costs.push(match fields.get(*key) {
            None if i == 2 || i == 3 => Some("0".into()),
            None | Some(Value::Null) if i == 4 => None,
            Some(Value::Number(n)) => {
                let value = n.as_str().parse::<f64>().map_err(|_| ())?;
                if !value.is_finite() || !(0.0..=999999.999999).contains(&value) {
                    return Err(());
                }
                Some(value.to_string())
            }
            _ => return Err(()),
        });
    }
    Ok(Pricing {
        provider: name("provider")?,
        model: name("model")?,
        costs,
    })
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let _ = match authorize(identity, &services, "billing:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "PUT" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "PUT".into()));
        return r;
    }
    let config = match input(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_pricing_request"),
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
            include_str!("../../sql/token_pricing_upsert.sql"),
            &[
                Some(&config.provider),
                Some(&config.model),
                config.costs[0].as_deref(),
                config.costs[1].as_deref(),
                config.costs[2].as_deref(),
                config.costs[3].as_deref(),
                config.costs[4].as_deref(),
            ],
        )?
        .ok_or(Error::Unavailable)?;
        let value = Value::Object(row);
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(_) => failure(503, "pricing_unavailable"),
    }
}
