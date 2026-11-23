//! Tenant subscription stage with durable instance-scaling intent.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
    user_subscription::Event,
};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Applied {
    Updated,
    Duplicate,
    UnknownCustomer,
    Missing,
    NotSubscription,
}
fn plan(price: Option<&str>) -> &'static str {
    match price {
        Some("price_1SoawKE8yr4fu4JjkHQA2Y2c") => "pro",
        Some("price_1SoawKE8yr4fu4Jj7iDEjsk6") => "enterprise",
        _ => "free",
    }
}
/// Internal inbox consumer. Scaling intent is persisted, never sent over the
/// network inside a database transaction. Overall event completion is separate.
pub fn process(
    config: &Config,
    event_id: &str,
    now: &Timestamp,
    scaling_enabled: bool,
) -> Result<Applied, Error> {
    if event_id.is_empty()
        || event_id.len() > 255
        || !event_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.query("SET LOCAL statement_timeout='15s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let Some(row) = one(
        &mut conn,
        "SELECT jsonb_build_object('event_type',event_type,'payload',payload,'done',tenant_processed_at IS NOT NULL) FROM stripe_webhook_inbox WHERE event_id=$1 AND octet_length(payload::text)<=2097152 FOR UPDATE",
        &[Some(event_id)],
    )?
    else {
        return Ok(Applied::Missing);
    };
    if row.get("done") == Some(&Value::Bool(true)) {
        return Ok(Applied::Duplicate);
    }
    let kind = text(&row, "event_type")?.ok_or(Error::Invalid)?;
    if !matches!(
        kind,
        "customer.subscription.created"
            | "customer.subscription.updated"
            | "customer.subscription.deleted"
            | "checkout.session.completed"
    ) {
        return Ok(Applied::NotSubscription);
    }
    let Some(Value::Object(payload)) = row.get("payload") else {
        return Err(Error::Invalid);
    };
    if text(payload, "id")? != Some(event_id) || text(payload, "type")? != Some(kind) {
        return Err(Error::Invalid);
    }
    let Some(Value::Object(data)) = payload.get("data") else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(subscription)) = data.get("object") else {
        return Err(Error::Invalid);
    };
    if kind == "checkout.session.completed" {
        return checkout(&mut conn, event_id, subscription, now);
    }
    let event = Event::parse(event_id, kind, subscription)?;
    let tenants = rows(
        &mut conn,
        "SELECT jsonb_build_object('id',id,'plan',plan,'namespace',k8s_namespace) FROM tenants WHERE stripe_customer_id=$1 ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(event.customer())],
    )?;
    let tenant = match tenants.as_slice() {
        [] => return Ok(Applied::UnknownCustomer),
        [t] => t,
        _ => return Err(Error::Conflict),
    };
    let tenant_id = text(tenant, "id")?.ok_or(Error::Invalid)?;
    let deleted = kind == "customer.subscription.deleted";
    let updated = kind == "customer.subscription.updated";
    let has_items = matches!(subscription.get("items"), Some(Value::Object(items))
        if matches!(items.get("data"), Some(Value::Array(items)) if !items.is_empty()));
    let chosen = if deleted || updated && matches!(event.status(), "unpaid" | "canceled") {
        "free"
    } else if updated && !has_items {
        text(tenant, "plan")?.ok_or(Error::Invalid)?
    } else {
        plan(event.price())
    };
    if !matches!(chosen, "free" | "pro" | "enterprise") {
        return Err(Error::Invalid);
    }
    // The legacy update handler changes the plan only; creation/deletion also
    // set/clear the subscription linkage.
    let linkage = if deleted {
        Some("")
    } else if updated {
        None
    } else {
        event.subscription()
    };
    one(&mut conn,"WITH changed AS (UPDATE tenants SET plan=$2,stripe_subscription_id=CASE WHEN $3::text IS NULL THEN stripe_subscription_id ELSE $3 END,updated_at=$4::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(tenant_id),Some(chosen),linkage,Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    if scaling_enabled && updated {
        let action = match event.status() {
            "unpaid" | "canceled" => Some("suspend"),
            "active" => Some("scale"),
            _ => None,
        };
        if let (Some(action), Some(namespace)) =
            (action, text(tenant, "namespace")?.filter(|s| !s.is_empty()))
        {
            one(&mut conn,"WITH added AS (INSERT INTO stripe_instance_actions(event_id,tenant_id,namespace,action,plan,created_at) VALUES ($1,$2,$3,$4,$5,$6::timestamptz) RETURNING event_id) SELECT to_jsonb(added) FROM added",&[Some(event_id),Some(tenant_id),Some(namespace),Some(action),Some(chosen),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
        }
    }
    finish(&mut conn, event_id, now)
}
fn finish(conn: &mut Session, event_id: &str, now: &Timestamp) -> Result<Applied, Error> {
    one(conn,"WITH changed AS (UPDATE stripe_webhook_inbox SET tenant_processed_at=$2::timestamptz WHERE event_id=$1 RETURNING event_id) SELECT to_jsonb(changed) FROM changed",&[Some(event_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    command(conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Applied::Updated)
}

fn checkout(
    conn: &mut Session,
    event_id: &str,
    session: &Object,
    now: &Timestamp,
) -> Result<Applied, Error> {
    if text(session, "mode")? != Some("subscription") {
        return finish(conn, event_id, now);
    }
    let id = |key: &str| -> Result<String, Error> {
        let value = match session.get(key) {
            Some(Value::String(s)) => s.as_str(),
            Some(Value::Object(o)) => text(o, "id")?.ok_or(Error::Invalid)?,
            _ => return Err(Error::Invalid),
        };
        if value.is_empty()
            || value.len() > 255
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(Error::Invalid);
        }
        Ok(value.into())
    };
    let customer = id("customer")?;
    let subscription = id("subscription")?;
    let reference = text(session, "client_reference_id")?;
    if reference.is_some_and(|s| s.len() > 255 || s.chars().any(char::is_control)) {
        return Err(Error::Invalid);
    }
    let mut tenant = if let Some(reference) = reference.filter(|s| !s.is_empty()) {
        one(
            conn,
            "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
            &[Some(reference)],
        )?
    } else {
        None
    };
    if tenant.is_none() {
        let candidates = rows(
            conn,
            "SELECT jsonb_build_object('id',id) FROM tenants WHERE stripe_customer_id=$1 ORDER BY id LIMIT 2 FOR UPDATE",
            &[Some(&customer)],
        )?;
        tenant = match candidates.as_slice() {
            [] => return Ok(Applied::UnknownCustomer),
            [t] => Some(t.clone()),
            _ => return Err(Error::Conflict),
        };
    }
    let tenant = tenant.ok_or(Error::Unavailable)?;
    let tenant_id = text(&tenant, "id")?.ok_or(Error::Invalid)?;
    one(conn,"WITH changed AS (UPDATE tenants SET stripe_customer_id=$2,stripe_subscription_id=$3,updated_at=$4::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(tenant_id),Some(&customer),Some(&subscription),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    finish(conn, event_id, now)
}
