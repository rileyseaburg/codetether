//! Tenant invoice endpoint: customer selection comes only from authoritative storage.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{Object, Value},
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/billing/invoices";
fn customer(services: &Services<'_>, tenant: &str) -> Result<Option<String>, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row = one(
        &mut c,
        "SELECT jsonb_build_object('customer',stripe_customer_id) FROM tenants WHERE id=$1",
        &[Some(tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    Ok(text(&row, "customer")?
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    client: Option<&LocalClient>,
) -> Response {
    let owner = match authorize(identity, &services, "billing:read") {
        Ok(o) => o,
        Err(r) => return r,
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let limit = if request.target == PATH {
        10
    } else if let Some(value) = request.target.strip_prefix(&format!("{PATH}?limit=")) {
        match value.parse::<u32>() {
            Ok(n) if (1..=100).contains(&n) => n,
            _ => return failure(422, "invalid_invoice_limit"),
        }
    } else {
        return failure(422, "invalid_invoice_query");
    };
    if !request.body.is_empty() {
        return failure(422, "invalid_invoice_query");
    }
    let Some(client) = client else {
        return failure(503, "tenant_billing_not_configured");
    };
    let customer_id = match customer(&services, &owner.0) {
        Ok(Some(c)) => c,
        Ok(None) => {
            return no_store(Response::json(
                200,
                &Value::Object(Object::from([("invoices".into(), Value::Array(vec![]))])),
            ));
        }
        Err(Error::Forbidden) => return failure(404, "tenant_not_found"),
        Err(_) => return failure(503,"billing_unavailable"),
    };
    let invoices = match crate::billing::invoices::fetch(client, &customer_id, limit) {
        Ok(v) => v,
        Err(_) => return failure(503, "invoices_unavailable"),
    };
    // Avoid exposing a response from a customer link replaced during the read.
    match authorize(identity, &services, "billing:read") {
        Ok(current) if current == owner => {}
        Ok(_) => return failure(403, "billing_owner_changed"),
        Err(r) => return r,
    }
    if customer(&services, &owner.0).ok().flatten().as_deref() != Some(&customer_id) {
        return failure(409, "billing_customer_changed");
    }
    no_store(Response::json(200, &invoices))
}
