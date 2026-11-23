//! Bounded Stripe v1 invoice listing through an explicit local TLS gateway.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error;
fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error),
    }
}
fn integer(o: &Object, key: &str) -> Result<i64, Error> {
    match o.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error),
        _ => Err(Error),
    }
}
fn id(s: &str, prefix: &str) -> bool {
    s.starts_with(prefix)
        && s.len() > prefix.len()
        && s.len() <= 255
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
pub fn fetch(client: &LocalClient, customer: &str, limit: u32) -> Result<Value, Error> {
    if !id(customer, "cus_") || !(1..=100).contains(&limit) {
        return Err(Error);
    }
    let response = client
        .get_json(&format!("/v1/invoices?customer={customer}&limit={limit}"))
        .map_err(|_| Error)?;
    if response.status != 200 {
        return Err(Error);
    }
    let Value::Object(body) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| Error)?).map_err(|_| Error)?
    else {
        return Err(Error);
    };
    normalize(&body, customer, limit)
}
fn normalize(body: &Object, customer: &str, limit: u32) -> Result<Value, Error> {
    if text(body, "object")? != "list" {
        return Err(Error);
    }
    let Some(Value::Array(rows)) = body.get("data") else {
        return Err(Error);
    };
    if rows.len() > limit as usize {
        return Err(Error);
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut invoices = vec![];
    for row in rows {
        let Value::Object(row) = row else {
            return Err(Error);
        };
        let invoice = text(row, "id")?;
        if !id(invoice, "in_")
            || !ids.insert(invoice)
            || text(row, "object")? != "invoice"
            || text(row, "customer")? != customer
        {
            return Err(Error);
        }
        let status = text(row, "status")?;
        if !["draft", "open", "paid", "void", "uncollectible"].contains(&status) {
            return Err(Error);
        }
        let currency = text(row, "currency")?;
        if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(Error);
        }
        let mut out = Object::from([
            ("id".into(), Value::String(invoice.into())),
            ("status".into(), Value::String(status.into())),
            ("currency".into(), Value::String(currency.into())),
        ]);
        for key in ["amount_due", "amount_paid"] {
            out.insert(key.into(), Value::from(integer(row, key)?));
        }
        for key in ["created", "period_start", "period_end"] {
            let time = Timestamp::from_epoch_seconds(integer(row, key)? as f64)
                .map_err(|_| Error)?
                .isoformat();
            out.insert(
                key.into(),
                Value::String(time.trim_end_matches("+00:00").into()),
            );
        }
        for (source, target) in [
            ("number", "number"),
            ("invoice_pdf", "pdf_url"),
            ("hosted_invoice_url", "hosted_invoice_url"),
        ] {
            let value = match row.get(source) {
                None | Some(Value::Null) => Value::Null,
                Some(Value::String(s)) if s.len() <= 8192 && !s.chars().any(char::is_control) => {
                    Value::String(s.clone())
                }
                _ => return Err(Error),
            };
            out.insert(target.into(), value);
        }
        invoices.push(Value::Object(out));
    }
    Ok(Value::Object(Object::from([(
        "invoices".into(),
        Value::Array(invoices),
    )])))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invoice_contract_and_customer_isolation() {
        let Value::Object(mut body)=json::parse(r#"{"object":"list","data":[{"id":"in_one","object":"invoice","customer":"cus_one","status":"paid","amount_due":2900,"amount_paid":2900,"currency":"usd","created":0,"period_start":0,"period_end":86400,"invoice_pdf":null,"hosted_invoice_url":null,"number":"INV-1"}]}"#).unwrap() else{panic!()};
        let output = normalize(&body, "cus_one", 10).unwrap();
        assert!(json::encode(&output).contains("1970-01-02T00:00:00"));
        assert!(!json::encode(&output).contains("customer"));
        assert_eq!(normalize(&body, "cus_other", 10), Err(Error));
        assert_eq!(normalize(&body, "cus_one", 0), Err(Error));
        let Some(Value::Array(mut rows)) = body.get("data").cloned() else {
            panic!()
        };
        rows.push(rows[0].clone());
        body.insert("data".into(),Value::Array(rows));
        assert_eq!(normalize(&body, "cus_one", 10), Err(Error));
    }
}
