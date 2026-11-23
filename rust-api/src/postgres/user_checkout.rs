//! User checkout linking with a trusted subscription lookup outside DB locks.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
    user_subscription::{self, Applied, Event},
};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Updated,
    Duplicate,
    Missing,
    NotCheckout,
    UnknownUser,
}
fn id(s: &str) -> Result<&str, Error> {
    if s.is_empty() || s.len() > 255 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Err(Error::Invalid)
    } else {
        Ok(s)
    }
}
fn reference(o: &Object, key: &str) -> Result<String, Error> {
    let value = match o.get(key) {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Object(o)) => text(o, "id")?.ok_or(Error::Invalid)?,
        _ => return Err(Error::Invalid),
    };
    Ok(id(value)?.into())
}
fn load(conn: &mut Session, event_id: &str, lock: bool) -> Result<Option<Object>, Error> {
    let query = format!(
        "SELECT jsonb_build_object('event_type',event_type,'payload',payload,'done',user_processed_at IS NOT NULL) FROM stripe_webhook_inbox WHERE event_id=$1 AND octet_length(payload::text)<=2097152{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    one(conn, &query, &[Some(event_id)])
}
fn begin(config: &Config) -> Result<Session, Error> {
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.query("SET LOCAL statement_timeout='15s'", &[])
        .map_err(|_| Error::Unavailable)?;
    Ok(conn)
}
fn finish(conn: &mut Session, event_id: &str, now: &Timestamp) -> Result<Outcome, Error> {
    one(conn,"WITH changed AS (UPDATE stripe_webhook_inbox SET user_processed_at=$2::timestamptz WHERE event_id=$1 RETURNING event_id) SELECT to_jsonb(changed) FROM changed",&[Some(event_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    command(conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Outcome::Updated)
}
/// Gateway must terminate authenticated Stripe TLS and supply upstream API
/// credentials/version. This is the standard Stripe GET path, not a new protocol.
pub fn fetch(client: &LocalClient, subscription_id: &str) -> Result<Object, Error> {
    let response = client
        .get_json(&format!("/v1/subscriptions/{}", id(subscription_id)?))
        .map_err(|_| Error::Unavailable)?;
    if response.status != 200 || response.body.len() > 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    let Value::Object(body) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    if text(&body, "id")? != Some(subscription_id) || text(&body, "object")? != Some("subscription")
    {
        return Err(Error::Invalid);
    }
    Ok(body)
}
/// The callback must return a subscription obtained from the trusted Stripe
/// service, never a caller-supplied body. No DB locks are held while it runs.
pub fn process(
    config: &Config,
    event_id: &str,
    now: &Timestamp,
    lookup: impl FnOnce(&str) -> Result<Object, Error>,
) -> Result<Outcome, Error> {
    id(event_id)?;
    let mut conn = begin(config)?;
    let Some(original) = load(&mut conn, event_id, false)? else {
        return Ok(Outcome::Missing);
    };
    if text(&original, "event_type")? != Some("checkout.session.completed") {
        return Ok(Outcome::NotCheckout);
    }
    if original.get("done") == Some(&Value::Bool(true)) {
        return Ok(Outcome::Duplicate);
    }
    let Some(Value::Object(payload)) = original.get("payload") else {
        return Err(Error::Invalid);
    };
    if text(payload, "id")? != Some(event_id)
        || text(payload, "type")? != Some("checkout.session.completed")
    {
        return Err(Error::Invalid);
    }
    let Some(Value::Object(data)) = payload.get("data") else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(session)) = data.get("object") else {
        return Err(Error::Invalid);
    };
    let is_subscription = text(session, "mode")? == Some("subscription");
    drop(conn);
    let fetched = if is_subscription {
        let subscription = reference(session, "subscription")?;
        let customer = reference(session, "customer")?;
        let body = lookup(&subscription)?;
        let event = Event::checkout(event_id, &body)?;
        if event.subscription() != Some(subscription.as_str())
            || event.customer() != customer
            || text(&body, "object")? != Some("subscription")
        {
            return Err(Error::Conflict);
        }
        Some(event)
    } else {
        None
    };
    let mut conn = begin(config)?;
    let current = load(&mut conn, event_id, true)?.ok_or(Error::Conflict)?;
    if current.get("done") == Some(&Value::Bool(true)) {
        return Ok(Outcome::Duplicate);
    }
    if current.get("payload") != original.get("payload")
        || current.get("event_type") != original.get("event_type")
    {
        return Err(Error::Conflict);
    }
    let Some(event) = fetched else {
        return finish(&mut conn, event_id, now);
    };
    // Preserve reference -> linked customer -> email lookup precedence.
    let mut user = None;
    for (column, value) in [
        ("id", text(session, "client_reference_id")?),
        ("stripe_customer_id", Some(event.customer())),
        ("email", text(session, "customer_email")?),
    ] {
        if let Some(value) = value.filter(|s| !s.is_empty()) {
            if value.len() > 2048 || value.chars().any(char::is_control) {
                return Err(Error::Invalid);
            }
            let query = format!(
                "SELECT jsonb_build_object('id',id,'customer',stripe_customer_id) FROM users WHERE {column}=$1 ORDER BY id LIMIT 2 FOR UPDATE"
            );
            let lookup_value = if column == "email" {
                value.to_lowercase()
            } else {
                value.to_owned()
            };
            let candidates = rows(&mut conn, &query, &[Some(&lookup_value)])?;
            match candidates.as_slice() {
                [] => (),
                [candidate] => {
                    user = Some(candidate.clone());
                    break;
                }
                _ => return Err(Error::Conflict),
            }
        }
    }
    let Some(user) = user else {
        return Ok(Outcome::UnknownUser);
    };
    let user_id = text(&user, "id")?.ok_or(Error::Invalid)?;
    if text(&user, "customer")?
        .is_some_and(|existing| !existing.is_empty() && existing != event.customer())
    {
        return Err(Error::Conflict);
    }
    one(&mut conn,"WITH changed AS (UPDATE users SET stripe_customer_id=$2,updated_at=$3::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(user_id),Some(event.customer()),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    if user_subscription::apply_in_transaction(&mut conn, &event, now)? == Applied::UnknownCustomer
    {
        return Err(Error::Conflict);
    }
    finish(&mut conn, event_id, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufReader, net::TcpListener, time::Duration};
    #[test]
    fn lookup_uses_standard_path_and_rejects_wrong_resources() {
        for (status, returned_id, expected_ok) in [
            (200, "sub_expected", true),
            (200, "sub_other", false),
            (503, "sub_expected", false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
                .unwrap()
                .with_bearer("gateway-token")
                .unwrap();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let request = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
                assert_eq!(request.method, "GET");
                assert_eq!(request.target, "/v1/subscriptions/sub_expected");
                assert_eq!(
                    request.header_values("authorization").next(),
                    Some(b"Bearer gateway-token".as_slice())
                );
                let mut body = Object::new();
                body.insert("id".into(), Value::String(returned_id.into()));
                body.insert("object".into(), Value::String("subscription".into()));
                let response = crate::http::Response::json(status, &Value::Object(body));
                crate::http::write_response(&mut stream, &response, false).unwrap();
            });
            assert_eq!(fetch(&client, "sub_expected").is_ok(), expected_ok);
            server.join().unwrap();
            assert_eq!(fetch(&client, "../other"), Err(Error::Invalid));
        }
    }
}
