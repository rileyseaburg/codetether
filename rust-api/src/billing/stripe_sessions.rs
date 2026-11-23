//! Stripe v1 customer/hosted-session operations through the configured TLS gateway.
//! Callers own authorization, durable operation keys, customer linkage, and return
//! URL allowlists. This adapter never retries or follows redirects. Gateway owns
//! upstream TLS, credentials and the configured Stripe API version.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Rejected(u16),
    OutcomeUnknown,
}
/// Deliberately no Debug: session URLs contain bearer-like access tokens.
pub struct Session {
    pub id: String,
    pub url: String,
}
pub struct Checkout<'a> {
    pub customer: &'a str,
    pub user: &'a str,
    pub price: &'a str,
    pub success_url: &'a str,
    pub cancel_url: &'a str,
}
fn text(s: &str, limit: usize) -> bool {
    !s.is_empty() && s.len() <= limit && !s.chars().any(char::is_control)
}
fn id(s: &str, prefix: &str) -> bool {
    s.starts_with(prefix)
        && s.len() > prefix.len()
        && s.len() <= 255
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
// URLs are only returned/passed to Stripe, never fetched here. Deployment-specific
// allowed origins must still be checked by the authenticated route.
fn url(s: &str) -> bool {
    if !text(s, 4096) || s.chars().any(char::is_whitespace) || s.contains('\\') {
        return false;
    }
    let Some(rest) = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
    else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !host.contains('@')
}
fn field<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::OutcomeUnknown),
    }
}
fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            use std::fmt::Write;
            write!(out, "%{b:02X}").unwrap();
        }
    }
    out
}
pub(super) fn post(
    client: &LocalClient,
    path: &str,
    key: &str,
    fields: &[(&str, &str)],
) -> Result<Object, Error> {
    // Validate before opening a socket, including the operation key.
    if key.is_empty()
        || key.len() > 255
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    let body = fields
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let response = client
        .post_idempotent_form(path, body.as_bytes(), key)
        .map_err(|_| Error::OutcomeUnknown)?;
    // A 5xx, malformed success, redirect or transport failure may follow a
    // successful remote mutation. Never infer that it is safe to use a new key.
    if (400..500).contains(&response.status) {
        return Err(Error::Rejected(response.status));
    }
    if response.status != 200 {
        return Err(Error::OutcomeUnknown);
    }
    match std::str::from_utf8(&response.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(Error::OutcomeUnknown),
    }
}
pub fn customer(
    client: &LocalClient,
    key: &str,
    user: &str,
    email: &str,
    name: Option<&str>,
) -> Result<String, Error> {
    if !text(user, 200) || !text(email, 512) || name.is_some_and(|n| !text(n, 512)) {
        return Err(Error::Invalid);
    }
    let mut fields = vec![("email", email), ("metadata[user_id]", user)];
    if let Some(name) = name {
        fields.push(("name", name));
    }
    let result = post(client, "/v1/customers", key, &fields)?;
    let customer = field(&result, "id")?;
    let linked = match result.get("metadata") {
        Some(Value::Object(o)) => field(o, "user_id")?,
        _ => return Err(Error::OutcomeUnknown),
    };
    if field(&result, "object")? != "customer"
        || !id(customer, "cus_")
        || linked != user
        || field(&result, "email")? != email
    {
        return Err(Error::OutcomeUnknown);
    }
    Ok(customer.into())
}
pub fn checkout(client: &LocalClient, key: &str, request: Checkout<'_>) -> Result<Session, Error> {
    let Checkout {
        customer,
        user,
        price,
        success_url,
        cancel_url,
    } = request;
    if !id(customer, "cus_")
        || !id(price, "price_")
        || !text(user, 200)
        || !url(success_url)
        || !url(cancel_url)
    {
        return Err(Error::Invalid);
    }
    let result = post(
        client,
        "/v1/checkout/sessions",
        key,
        &[
            ("customer", customer),
            ("client_reference_id", user),
            ("mode", "subscription"),
            ("line_items[0][price]", price),
            ("line_items[0][quantity]", "1"),
            ("success_url", success_url),
            ("cancel_url", cancel_url),
            ("subscription_data[metadata][user_id]", user),
        ],
    )?;
    if field(&result, "customer")? != customer
        || field(&result, "client_reference_id")? != user
        || field(&result, "mode")? != "subscription"
    {
        return Err(Error::OutcomeUnknown);
    }
    session(&result, "checkout.session", "cs_")
}
pub fn portal(
    client: &LocalClient,
    key: &str,
    customer: &str,
    return_url: &str,
) -> Result<Session, Error> {
    if !id(customer, "cus_") || !url(return_url) {
        return Err(Error::Invalid);
    }
    let result = post(
        client,
        "/v1/billing_portal/sessions",
        key,
        &[("customer", customer), ("return_url", return_url)],
    )?;
    if field(&result, "customer")? != customer {
        return Err(Error::OutcomeUnknown);
    }
    session(&result, "billing_portal.session", "bps_")
}
fn session(result: &Object, object: &str, prefix: &str) -> Result<Session, Error> {
    let session_id = field(result, "id")?;
    let location = field(result, "url")?;
    if field(result, "object")? != object
        || !id(session_id, prefix)
        || !url(location)
        || !location.starts_with("https://")
    {
        return Err(Error::OutcomeUnknown);
    }
    Ok(Session {
        id: session_id.into(),
        url: location.into(),
    })
}

/// Tenant checkout intentionally omits user metadata and client_reference_id,
/// matching the existing customer-linked tenant billing contract.
pub fn tenant_checkout(
    client: &LocalClient,
    key: &str,
    customer: &str,
    price: &str,
    success_url: &str,
    cancel_url: &str,
) -> Result<Session, Error> {
    if !id(customer, "cus_") || !id(price, "price_") || !url(success_url) || !url(cancel_url) {
        return Err(Error::Invalid);
    }
    let result = post(
        client,
        "/v1/checkout/sessions",
        key,
        &[
            ("customer", customer),
            ("mode", "subscription"),
            ("line_items[0][price]", price),
            ("line_items[0][quantity]", "1"),
            ("success_url", success_url),
            ("cancel_url", cancel_url),
        ],
    )?;
    if field(&result, "customer")? != customer || field(&result, "mode")? != "subscription" {
        return Err(Error::OutcomeUnknown);
    }
    session(&result, "checkout.session", "cs_")
}

/// None means explicitly deleted or missing; errors must never trigger replacement.
/// The caller must obtain `customer` from its authorized tenant database record.
pub fn tenant_customer(
    client: &LocalClient,
    customer: &str,
    tenant: &str,
) -> Result<Option<bool>, Error> {
    if !id(customer, "cus_") || !text(tenant, 200) {
        return Err(Error::Invalid);
    }
    let response = client
        .get_json(&format!("/v1/customers/{customer}"))
        .map_err(|_| Error::OutcomeUnknown)?;
    let result = match std::str::from_utf8(&response.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    {
        Some(Value::Object(o)) => o,
        _ => return Err(Error::OutcomeUnknown),
    };
    if response.status == 404 {
        if let Some(Value::Object(error)) = result.get("error")
            && field(error, "code")? == "resource_missing"
        {
            return Ok(None);
        }
        return Err(Error::Rejected(404));
    }
    if response.status != 200 {
        return Err(Error::OutcomeUnknown);
    }
    if field(&result, "id")? != customer || field(&result, "object")? != "customer" {
        return Err(Error::OutcomeUnknown);
    }
    match result.get("deleted") {
        Some(Value::Bool(true)) => return Ok(None),
        None | Some(Value::Bool(false)) => {}
        _ => return Err(Error::OutcomeUnknown),
    }
    // Older customer records may lack metadata; their database link is authoritative.
    // Explicitly conflicting tenant metadata is never accepted.
    match result.get("metadata") {
        Some(Value::Object(metadata)) => match metadata.get("tenant_id") {
            None => {}
            Some(Value::String(owner)) if owner == tenant => {}
            _ => return Err(Error::OutcomeUnknown),
        },
        _ => return Err(Error::OutcomeUnknown),
    }
    match result.get("default_source") {
        None | Some(Value::Null) => Ok(Some(false)),
        Some(Value::String(source)) if text(source, 255) => Ok(Some(true)),
        Some(Value::Object(source)) if text(field(source, "id")?, 255) => Ok(Some(true)),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub fn create_tenant_customer(
    client: &LocalClient,
    key: &str,
    tenant: &str,
    email: &str,
    name: Option<&str>,
) -> Result<String, Error> {
    if !text(tenant, 200) || !text(email, 512) || name.is_some_and(|n| !text(n, 256)) {
        return Err(Error::Invalid);
    }
    let mut fields = vec![("email", email), ("metadata[tenant_id]", tenant)];
    if let Some(name) = name {
        fields.push(("name", name));
    }
    let result = post(client, "/v1/customers", key, &fields)?;
    let customer = field(&result, "id")?;
    let owner = match result.get("metadata") {
        Some(Value::Object(metadata)) => field(metadata, "tenant_id")?,
        _ => return Err(Error::OutcomeUnknown),
    };
    if field(&result, "object")? != "customer"
        || !id(customer, "cus_")
        || owner != tenant
        || field(&result, "email")? != email
        || !matches!(result.get("deleted"), None | Some(Value::Bool(false)))
    {
        return Err(Error::OutcomeUnknown);
    }
    Ok(customer.into())
}
