//! Authorized tenant billing-model updates.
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
pub const PATH: &str = "/v1/token-billing/config/billing-model";
struct Config {
    model: String,
    limit: Option<String>,
    alert: Option<String>,
    markup: String,
}
fn input(request: &Request) -> Result<Config, ()> {
    if request.target.contains('?') || request.body.len() > 4096 {
        return Err(());
    }
    let Value::Object(fields) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    if fields.keys().any(|k| {
        ![
            "monthly_limit_cents",
            "monthly_alert_cents",
            "billing_model",
            "markup_percent",
        ]
        .contains(&k.as_str())
    }) {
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
    let model = match fields.get("billing_model") {
        Some(Value::String(s)) if ["subscription", "prepaid", "metered"].contains(&s.as_str()) => {
            s.clone()
        }
        _ => return Err(()),
    };
    let markup = match fields.get("markup_percent") {
        None => "0".to_owned(),
        Some(Value::Number(n)) => {
            let value = n.as_str().parse::<f64>().map_err(|_| ())?;
            if !value.is_finite() || !(0.0..=100.0).contains(&value) {
                return Err(());
            }
            n.as_str().to_owned()
        }
        _ => return Err(()),
    };
    Ok(Config {
        model,
        limit: amount("monthly_limit_cents")?,
        alert: amount("monthly_alert_cents")?,
        markup,
    })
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
    let config = match input(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_billing_model"),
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
            "WITH updated AS (UPDATE tenants SET monthly_spend_limit_cents=$2::integer, monthly_spend_alert_cents=$3::integer, billing_model=$4, token_markup_percent=$5::numeric WHERE id=$1 RETURNING billing_model) SELECT jsonb_build_object('status','ok','billing_model',billing_model) FROM updated",
            &[Some(&tenant), config.limit.as_deref(), config.alert.as_deref(), Some(&config.model), Some(&config.markup)],
        )?
        .ok_or(Error::Unavailable)?;
        let value = Value::Object(row);
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(_) => failure(503, "billing_model_unavailable"),
    }
}
