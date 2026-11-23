//! Stripe subscription reads, preserving the tenant-facing four-field response.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error;
fn text<'a>(o: &'a Object, k: &str) -> Result<&'a str, Error> {
    match o.get(k) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error),
    }
}
fn id(s: &str, prefix: &str) -> bool {
    s.starts_with(prefix)
        && s.len() > prefix.len()
        && s.len() <= 255
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
pub fn fallback(plan: &str) -> Value {
    Value::Object(Object::from([
        ("plan".into(), Value::String(plan.into())),
        ("status".into(), Value::String("active".into())),
        ("current_period_end".into(), Value::Null),
        ("cancel_at_period_end".into(), Value::Bool(false)),
    ]))
}
pub fn fetch(
    client: &LocalClient,
    subscription: &str,
    customer: &str,
    plan: &str,
) -> Result<Value, Error> {
    if !id(subscription, "sub_") || !id(customer, "cus_") {
        return Err(Error);
    }
    let response = client
        .get_json(&format!("/v1/subscriptions/{subscription}"))
        .map_err(|_| Error)?;
    let Value::Object(body) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| Error)?).map_err(|_| Error)?
    else {
        return Err(Error);
    };
    if response.status == 404 {
        if let Some(Value::Object(error)) = body.get("error")
            && text(error, "code") == Ok("resource_missing")
        {
            return Ok(fallback(plan));
        }
        return Err(Error);
    }
    if response.status != 200 {
        return Err(Error);
    }
    normalize(&body, subscription, customer, plan)
}
fn normalize(
    body: &Object,
    subscription: &str,
    customer: &str,
    stored_plan: &str,
) -> Result<Value, Error> {
    if text(body, "id")? != subscription || text(body, "object")? != "subscription" {
        return Err(Error);
    }
    let customer_ref = match body.get("customer") {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Object(o)) => text(o, "id")?,
        _ => return Err(Error),
    };
    if customer_ref != customer {
        return Err(Error);
    }
    let status = text(body, "status")?;
    if ![
        "incomplete",
        "incomplete_expired",
        "trialing",
        "active",
        "past_due",
        "canceled",
        "unpaid",
        "paused",
    ]
    .contains(&status)
    {
        return Err(Error);
    }
    let Some(Value::Object(items)) = body.get("items") else {
        return Err(Error);
    };
    let Some(Value::Array(items)) = items.get("data") else {
        return Err(Error);
    };
    if items.len() > 100 {
        return Err(Error);
    }
    let first = match items.first() {
        None => None,
        Some(Value::Object(o)) => Some(o),
        _ => return Err(Error),
    };
    let price = match first.and_then(|o| o.get("price")) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Object(o)) => Some(text(o, "id")?),
        _ => return Err(Error),
    };
    let plan = match price {
        Some("price_1SoawKE8yr4fu4JjkHQA2Y2c") => "pro",
        Some("price_1SoawKE8yr4fu4Jj7iDEjsk6") => "enterprise",
        _ => stored_plan,
    };
    let end = match first
        .and_then(|o| o.get("current_period_end"))
        .or_else(|| body.get("current_period_end"))
    {
        None | Some(Value::Null) => Value::Null,
        Some(Value::Number(n)) => {
            let seconds = n.as_str().parse::<i64>().map_err(|_| Error)?;
            Value::String(
                Timestamp::from_epoch_seconds(seconds as f64)
                    .map_err(|_| Error)?
                    .isoformat()
                    .trim_end_matches("+00:00")
                    .into(),
            )
        }
        _ => return Err(Error),
    };
    let cancel = match body.get("cancel_at_period_end") {
        None => false,
        Some(Value::Bool(b)) => *b,
        _ => return Err(Error),
    };
    Ok(Value::Object(Object::from([
        ("plan".into(), Value::String(plan.into())),
        ("status".into(), Value::String(status.into())),
        ("current_period_end".into(), end),
        ("cancel_at_period_end".into(), Value::Bool(cancel)),
    ])))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modern_periods_and_legacy_fallback() {
        let Value::Object(mut body)=json::parse(r#"{"id":"sub_one","object":"subscription","customer":{"id":"cus_one"},"status":"trialing","cancel_at_period_end":true,"current_period_end":0,"items":{"data":[{"price":{"id":"price_1SoawKE8yr4fu4JjkHQA2Y2c"},"current_period_end":86400}]}}"#).unwrap() else{panic!()};
        assert_eq!(normalize(&body,"sub_one","cus_one","free").unwrap(),json::parse(r#"{"plan":"pro","status":"trialing","current_period_end":"1970-01-02T00:00:00","cancel_at_period_end":true}"#).unwrap());
        assert_eq!(
            normalize(&body, "sub_one", "cus_foreign", "free"),
            Err(Error)
        );
        body.insert(
            "items".into(),
            json::parse(r#"{"data":[{"price":"price_unknown"}]}"#).unwrap(),
        );
        assert_eq!(normalize(&body,"sub_one","cus_one","enterprise").unwrap(),json::parse(r#"{"plan":"enterprise","status":"trialing","current_period_end":"1970-01-01T00:00:00","cancel_at_period_end":true}"#).unwrap());
    }
}
