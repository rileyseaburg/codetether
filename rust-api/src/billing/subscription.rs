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
/// Verified remote ownership snapshot. Constructed only by a successful read.
pub struct Owned {
    subscription: String,
    customer: String,
    body: Object,
}
#[derive(Clone, Copy)]
pub enum Mutation<'a> {
    Cancel { at_period_end: bool },
    Change { price: &'a str },
}
pub fn prepare(client: &LocalClient, subscription: &str, customer: &str) -> Result<Owned, Error> {
    if !id(subscription, "sub_") || !id(customer, "cus_") {
        return Err(Error);
    }
    let response = client
        .get_json(&format!("/v1/subscriptions/{subscription}"))
        .map_err(|_| Error)?;
    if response.status != 200 {
        return Err(Error);
    }
    let Value::Object(body) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| Error)?).map_err(|_| Error)?
    else {
        return Err(Error);
    };
    normalize(&body, subscription, customer, "free")?;
    Ok(Owned {
        subscription: subscription.into(),
        customer: customer.into(),
        body,
    })
}
fn first_item(body: &Object) -> Result<&Object, Error> {
    let Some(Value::Object(items)) = body.get("items") else {
        return Err(Error);
    };
    let Some(Value::Array(items)) = items.get("data") else {
        return Err(Error);
    };
    match items.first() {
        Some(Value::Object(item)) => Ok(item),
        _ => Err(Error),
    }
}
/// The caller must durably claim the operation and recheck authorization before this call.
pub fn mutate(
    client: &LocalClient,
    key: &str,
    owned: &Owned,
    change: Mutation<'_>,
    plan: &str,
) -> Result<Value, super::stripe_sessions::Error> {
    use super::stripe_sessions::{self, Error as E};
    if key.is_empty()
        || key.len() > 255
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(E::Invalid);
    }
    let path = format!("/v1/subscriptions/{}", owned.subscription);
    let body = match change {
        Mutation::Cancel {
            at_period_end: true,
        } => stripe_sessions::post(client, &path, key, &[("cancel_at_period_end", "true")])?,
        Mutation::Cancel {
            at_period_end: false,
        } => {
            // Stripe DELETE is idempotent; the local durable claim still forbids blind replay.
            let response = client
                .delete_json(&path, b"")
                .map_err(|_| E::OutcomeUnknown)?;
            if (400..500).contains(&response.status) {
                return Err(E::Rejected(response.status));
            }
            if response.status != 200 {
                return Err(E::OutcomeUnknown);
            }
            match std::str::from_utf8(&response.body)
                .ok()
                .and_then(|s| json::parse(s).ok())
            {
                Some(Value::Object(body)) => body,
                _ => return Err(E::OutcomeUnknown),
            }
        }
        Mutation::Change { price } => {
            if !id(price, "price_") {
                return Err(E::Invalid);
            }
            let item = first_item(&owned.body).map_err(|_| E::Invalid)?;
            let item_id = text(item, "id").map_err(|_| E::Invalid)?;
            if !id(item_id, "si_") {
                return Err(E::Invalid);
            }
            stripe_sessions::post(
                client,
                &path,
                key,
                &[
                    ("items[0][id]", item_id),
                    ("items[0][price]", price),
                    ("proration_behavior", "create_prorations"),
                ],
            )?
        }
    };
    let result = normalize(&body, &owned.subscription, &owned.customer, plan)
        .map_err(|_| E::OutcomeUnknown)?;
    match change {
        Mutation::Cancel {
            at_period_end: true,
        } if body.get("cancel_at_period_end") != Some(&Value::Bool(true)) => {
            return Err(E::OutcomeUnknown);
        }
        Mutation::Cancel {
            at_period_end: false,
        } if text(&body, "status") != Ok("canceled") => return Err(E::OutcomeUnknown),
        Mutation::Change { price } => {
            let item = first_item(&body).map_err(|_| E::OutcomeUnknown)?;
            let actual = match item.get("price") {
                Some(Value::String(s)) => s.as_str(),
                Some(Value::Object(o)) => text(o, "id").map_err(|_| E::OutcomeUnknown)?,
                _ => return Err(E::OutcomeUnknown),
            };
            if actual != price
                || text(item, "id")
                    != text(
                        first_item(&owned.body).map_err(|_| E::OutcomeUnknown)?,
                        "id",
                    )
            {
                return Err(E::OutcomeUnknown);
            }
        }
        _ => {}
    }
    Ok(result)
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
