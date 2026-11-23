//! Live tenant subscription state with ownership rechecks around Stripe reads.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    billing::subscription,
    http::{Request, Response, client::LocalClient},
    json::Object,
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/billing/subscription";
fn tenant(services: &Services<'_>, id: &str) -> Result<Object, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"SELECT jsonb_build_object('customer',stripe_customer_id,'subscription',stripe_subscription_id,'plan',COALESCE(plan,'free')) FROM tenants WHERE id=$1",&[Some(id)])?.ok_or(Error::Forbidden)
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
    if request.target != PATH || !request.body.is_empty() {
        return failure(422, "invalid_subscription_request");
    }
    let Some(client) = client else {
        return failure(503, "tenant_billing_not_configured");
    };
    let row = match tenant(&services, &owner.0) {
        Ok(row) => row,
        Err(Error::Forbidden) => return failure(404, "tenant_not_found"),
        Err(_) => return failure(503, "billing_unavailable"),
    };
    let result = (|| {
        let plan = text(&row, "plan")?.ok_or(Error::Unavailable)?;
        let Some(id) = text(&row, "subscription")?.filter(|s| !s.is_empty()) else {
            return Ok(subscription::fallback(plan));
        };
        let customer = text(&row, "customer")?.ok_or(Error::Conflict)?;
        subscription::fetch(client, id, customer, plan).map_err(|_| Error::Unavailable)
    })();
    let value = match result {
        Ok(v) => v,
        Err(_) => return failure(503, "subscription_unavailable"),
    };
    match authorize(identity, &services, "billing:read") {
        Ok(current) if current == owner => {}
        Ok(_) => return failure(403, "billing_owner_changed"),
        Err(r) => return r,
    }
    if tenant(&services, &owner.0).ok().as_ref() != Some(&row) {
        return failure(409, "billing_subscription_changed");
    }
    no_store(Response::json(200, &value))
}
