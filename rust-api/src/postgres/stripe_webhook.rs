//! Verified Stripe snapshot events, durably accepted before HTTP acknowledgement.
//! Inbox acceptance is not billing completion. A processor must commit effects
//! and completion together; this module never writes legacy stripe_events.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    usage::Config,
};
use crate::{
    http::{Request, Response},
    identity::stripe::Verifier,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/webhooks/stripe";

fn field<'a>(object: &'a Object, key: &str) -> Result<&'a str, Error> {
    match object.get(key) {
        Some(Value::String(s))
            if !s.is_empty()
                && s.len() <= 255
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.')) =>
        {
            Ok(s)
        }
        _ => Err(Error::Invalid),
    }
}
/// Only signature-verified requests can invoke the storage callback.
/// The callback must return success only after its transaction is committed.
pub fn handle_with(
    request: &Request,
    verifier: &Verifier,
    now: u64,
    save: impl FnOnce(&Object, u64) -> Result<bool, Error>,
) -> Response {
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.target != PATH {
        return failure(400, "invalid_webhook_target");
    }
    let mut headers = request.header_values("stripe-signature");
    let header = match (headers.next(), headers.next()) {
        (Some(h), None) => match std::str::from_utf8(h) {
            Ok(h) => h,
            Err(_) => return failure(400, "invalid_signature"),
        },
        _ => return failure(400, "invalid_signature"),
    };
    let signed_at = match verifier.verify(header, &request.body, now) {
        Ok(t) => t,
        Err(_) => return failure(400, "invalid_signature"),
    };
    let payload = match std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    {
        Some(Value::Object(o)) => o,
        _ => return failure(400, "invalid_event"),
    };
    // This endpoint consumes snapshot events. Thin notifications require a
    // separately authenticated Stripe retrieval before processing.
    if field(&payload, "id").is_err()
        || field(&payload, "type").is_err()
        || !matches!(payload.get("object"),Some(Value::String(s)) if s=="event")
        || !matches!(payload.get("data"),Some(Value::Object(d)) if matches!(d.get("object"),Some(Value::Object(_))))
    {
        return failure(400, "invalid_event");
    }
    match save(&payload, signed_at) {
        Ok(duplicate) => {
            let mut body = Object::new();
            body.insert("status".into(), Value::String("ok".into()));
            body.insert("duplicate".into(), Value::Bool(duplicate));
            no_store(Response::json(200, &Value::Object(body)))
        }
        Err(Error::Conflict) => failure(409, "event_id_conflict"),
        Err(_) => failure(503, "webhook_storage_unavailable"),
    }
}
fn store(
    config: &Config,
    payload: &Object,
    signed_at: u64,
    now: &Timestamp,
) -> Result<bool, Error> {
    let event_id = field(payload, "id")?;
    let event_type = field(payload, "type")?;
    let signed_at = i64::try_from(signed_at)
        .map_err(|_| Error::Invalid)?
        .to_string();
    let payload = json::encode(&Value::Object(payload.clone()));
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.query("SET LOCAL statement_timeout='15s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let inserted=one(&mut conn,"WITH added AS (INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ($1,$2,$3::jsonb,$4::timestamptz,$5::bigint) ON CONFLICT DO NOTHING RETURNING event_id) SELECT to_jsonb(added) FROM added",&[Some(event_id),Some(event_type),Some(&payload),Some(&now.isoformat()),Some(&signed_at)])?.is_some();
    if !inserted {
        let existing=one(&mut conn,"SELECT jsonb_build_object('matches',payload=$2::jsonb) FROM stripe_webhook_inbox WHERE event_id=$1",&[Some(event_id),Some(&payload)])?.ok_or(Error::Unavailable)?;
        if existing.get("matches") != Some(&Value::Bool(true)) {
            return Err(Error::Conflict);
        }
    }
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(!inserted)
}
pub fn handle(
    request: &Request,
    config: &Config,
    verifier: &Verifier,
    now: &Timestamp,
) -> Response {
    let epoch = Timestamp::from_epoch_seconds(0.0).expect("epoch");
    let seconds = now.elapsed_utc_micros(&epoch) / 1_000_000;
    let Ok(seconds) = u64::try_from(seconds) else {
        return failure(503, "invalid_server_time");
    };
    handle_with(request, verifier, seconds, |payload, signed_at| {
        store(config, payload, signed_at, now)
    })
}
/// Explicit opt-in until all inbox processors are available. Secrets are
/// provisioned by the deployment, never supplied in request metadata.
pub fn from_env(request: &Request, config: &Config, now: &Timestamp) -> Response {
    if std::env::var("CODETETHER_STRIPE_INBOX_ENABLED").as_deref() != Ok("true") {
        return failure(503, "stripe_inbox_disabled");
    }
    let mut secrets = vec![];
    for name in ["STRIPE_WEBHOOK_SECRET", "STRIPE_WEBHOOK_PREVIOUS_SECRET"] {
        match std::env::var(name) {
            Ok(s) => secrets.push(s),
            Err(std::env::VarError::NotPresent) if name.ends_with("PREVIOUS_SECRET") => (),
            Err(_) => return failure(503, "stripe_secret_unavailable"),
        }
    }
    let verifier = match Verifier::new(secrets) {
        Ok(v) => v,
        Err(_) => return failure(503, "stripe_secret_unavailable"),
    };
    handle(request, config, &verifier, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Header;
    const SECRET: &str = "whsec_native_test_secret";
    fn request(body: &[u8]) -> Request {
        let mut signed = b"1700000000.".to_vec();
        signed.extend_from_slice(body);
        let signature: String = crate::hash::hmac(SECRET.as_bytes(), &signed)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Request {
            method: "POST".into(),
            target: PATH.into(),
            body: body.into(),
            headers: vec![Header {
                name: "Stripe-Signature".into(),
                value: format!("t=1700000000,v1={signature}").into_bytes(),
            }],
            trailers: vec![],
        }
    }
    const BODY:&[u8]=br#"{"id":"evt_native","type":"customer.subscription.updated","object":"event","data":{"object":{"id":"sub_test"}}}"#;
    #[test]
    fn verification_precedes_storage_and_ack_follows_commit() {
        let verifier = Verifier::new(vec![SECRET.into()]).unwrap();
        let mut request = request(BODY);
        assert_eq!(
            handle_with(&request, &verifier, 1700000000, |body, t| {
                assert_eq!(field(body, "id"), Ok("evt_native"));
                assert_eq!(t, 1700000000);
                Ok(false)
            })
            .status,
            200
        );
        assert_eq!(
            handle_with(&request, &verifier, 1700000000, |_, _| Err(
                Error::OutcomeUnknown
            ))
            .status,
            503
        );
        assert_eq!(
            handle_with(&request, &verifier, 1700000000, |_, _| Err(Error::Conflict)).status,
            409
        );
        request.body.push(b' ');
        assert_eq!(
            handle_with(&request, &verifier, 1700000000, |_, _| panic!(
                "unverified storage"
            ))
            .status,
            400
        );
    }
    #[test]
    fn rejects_invalid_envelopes_headers_methods_and_timestamps() {
        let verifier = Verifier::new(vec![SECRET.into()]).unwrap();
        for body in [
            b"not json".as_slice(),
            br#"{"id":"evt_thin","type":"test"}"#,
        ] {
            assert_eq!(
                handle_with(&request(body), &verifier, 1700000000, |_, _| panic!(
                    "invalid event"
                ))
                .status,
                400
            );
        }
        let mut req = request(BODY);
        assert_eq!(
            handle_with(&req, &verifier, 1700000301, |_, _| panic!("stale event")).status,
            400
        );
        req.headers.push(req.headers[0].clone());
        assert_eq!(
            handle_with(&req, &verifier, 1700000000, |_, _| panic!(
                "duplicate header"
            ))
            .status,
            400
        );
        req.method = "GET".into();
        assert_eq!(
            handle_with(&req, &verifier, 1700000000, |_, _| panic!("GET")).status,
            405
        );
    }
}
