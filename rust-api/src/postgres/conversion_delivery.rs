//! Durable one-attempt delivery to the existing web conversion endpoints.
//! Internal callers must already be trusted to access global marketing data.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    timestamp::Timestamp,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Funnel,
    Google,
}
impl Target {
    fn name(self) -> &'static str {
        match self {
            Self::Funnel => "funnel",
            Self::Google => "google",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Delivered,
    Rejected,
    Unknown,
    Skipped,
    AlreadyAttempted,
}
pub trait Sender {
    fn send(&mut self, target: Target, body: &Value) -> Outcome;
}
pub struct LocalMarketing(pub LocalClient);
impl Sender for LocalMarketing {
    fn send(&mut self, target: Target, body: &Value) -> Outcome {
        let path = match target {
            Target::Funnel => "/api/optimization/assemble",
            Target::Google => "/api/google/conversions",
        };
        let Ok(response) = self.0.post_json(path, json::encode(body).as_bytes()) else {
            return Outcome::Unknown;
        };
        // A server error or invalid acknowledgement may follow an applied write.
        if (400..500).contains(&response.status) {
            return Outcome::Rejected;
        }
        if response.status != 200 {
            return Outcome::Unknown;
        }
        let Ok(Value::Object(body)) = std::str::from_utf8(&response.body)
            .ok()
            .and_then(|s| json::parse(s).ok())
            .ok_or(())
        else {
            return Outcome::Unknown;
        };
        // The web adapter also returns success=false after upstream transport
        // errors; that cannot prove that Google did not apply the conversion.
        if body.get("success") == Some(&Value::Bool(false)) {
            return Outcome::Unknown;
        }
        if body.get("success") != Some(&Value::Bool(true)) {
            return Outcome::Unknown;
        }
        if target == Target::Google && body.get("conversionsUploaded") != Some(&Value::from(1_u64))
        {
            return Outcome::Unknown;
        }
        Outcome::Delivered
    }
}

fn payload(row: &Object, target: Target) -> Result<Option<Value>, Error> {
    let event = text(row, "event_type")?.ok_or(Error::Invalid)?;
    let id = text(row, "id")?.ok_or(Error::Invalid)?;
    let cents = text(row, "value_cents")?
        .ok_or(Error::Invalid)?
        .parse::<u64>()
        .map_err(|_| Error::Invalid)?;
    if cents > 9_999_999_999 {
        return Err(Error::Invalid);
    }
    let mut body = Object::new();
    match target {
        Target::Funnel => {
            let event = match event {
                "signup" | "signup_complete" => "signup_complete",
                "subscription" | "subscription_start" => "subscription_start",
                "cta_click" => "cta_click",
                _ => return Ok(None),
            };
            let variants = match row.get("variant_ids") {
                Some(Value::Object(v)) => v,
                _ => return Err(Error::Invalid),
            };
            if variants.iter().count() > 128
                || variants
                    .iter()
                    .any(|(_, v)| !matches!(v,Value::String(s) if !s.is_empty() && s.len()<=256))
            {
                return Err(Error::Invalid);
            }
            let session = text(row, "session_id")?.filter(|s| !s.is_empty());
            if session.is_none() && variants.iter().next().is_none() {
                return Ok(None);
            }
            body.insert(
                "sessionId".into(),
                Value::String(session.unwrap_or(id).into()),
            );
            body.insert("eventType".into(), Value::String(event.into()));
            body.insert(
                "variantIds".into(),
                Value::Array(variants.iter().map(|(_, v)| v.clone()).collect()),
            );
            body.insert("valueCents".into(), Value::from(cents));
        }
        Target::Google => {
            // The current web contract requires email, even when gclid exists.
            let Some(email) = text(row, "email")?.filter(|s| !s.is_empty()) else {
                return Ok(None);
            };
            if !matches!(event, "signup" | "trial_start" | "subscription") {
                return Ok(None);
            }
            body.insert("action".into(), Value::String("track".into()));
            body.insert("eventType".into(), Value::String(event.into()));
            body.insert("email".into(), Value::String(email.into()));
            body.insert(
                "gclid".into(),
                row.get("gclid").cloned().unwrap_or(Value::Null),
            );
            body.insert(
                "orderId".into(),
                Value::String(
                    text(row, "order_id")?
                        .filter(|s| !s.is_empty())
                        .unwrap_or(id)
                        .into(),
                ),
            );
            body.insert(
                "valueDollars".into(),
                json::parse(&format!("{}.{:02}", cents / 100, cents % 100))
                    .map_err(|_| Error::Invalid)?,
            );
        }
    }
    let result = Value::Object(body);
    if json::encode(&result).len() > 65536 {
        return Err(Error::Invalid);
    }
    Ok(Some(result))
}

/// A durable `sending` marker is committed before network I/O. A crash or
/// uncertain result never automatically resends a possibly applied conversion.
/// These web endpoints do not offer a shared transactional/idempotency contract.
pub fn deliver(
    config: &Config,
    id: &str,
    target: Target,
    now: &Timestamp,
    sender: &mut impl Sender,
) -> Result<Outcome, Error> {
    if id.is_empty() || id.len() > 128 {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let row = one(&mut conn,"SELECT to_jsonb(c)||jsonb_build_object('value_cents',(value_dollars*100)::bigint::text) FROM conversion_events c WHERE id=$1 AND octet_length(to_jsonb(c)::text)<=131072 FOR UPDATE", &[Some(id)])?.ok_or(Error::Invalid)?;
    let flag = match target {
        Target::Funnel => "funnel_forwarded",
        Target::Google => "google_forwarded",
    };
    if row.get(flag) == Some(&Value::Bool(true)) {
        return Ok(Outcome::Delivered);
    }
    let Some(body) = payload(&row, target)? else {
        return Ok(Outcome::Skipped);
    };
    let claimed = one(
        &mut conn,
        "WITH added AS (INSERT INTO conversion_deliveries(conversion_id,target,state,attempted_at) VALUES ($1,$2,'sending',$3::timestamptz) ON CONFLICT DO NOTHING RETURNING conversion_id) SELECT to_jsonb(added) FROM added",
        &[Some(id), Some(target.name()), Some(&now.isoformat())],
    )?;
    if claimed.is_none() {
        return Ok(Outcome::AlreadyAttempted);
    }
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let outcome = match sender.send(target, &body) {
        Outcome::Delivered => Outcome::Delivered,
        Outcome::Rejected => Outcome::Rejected,
        _ => Outcome::Unknown,
    };
    // Failures after sending are uncertain, including a lost database connection.
    let finish = (|| {
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        one(
            &mut conn,
            "SELECT jsonb_build_object('id',id) FROM conversion_events WHERE id=$1 FOR UPDATE",
            &[Some(id)],
        )?
        .ok_or(Error::Unavailable)?;
        let state = match outcome {
            Outcome::Delivered => "delivered",
            Outcome::Rejected => "rejected",
            _ => "unknown",
        };
        one(&mut conn,"WITH changed AS (UPDATE conversion_deliveries SET state=$3 WHERE conversion_id=$1 AND target=$2 AND state='sending' RETURNING conversion_id) SELECT to_jsonb(changed) FROM changed",&[Some(id),Some(target.name()),Some(state)])?.ok_or(Error::Unavailable)?;
        if outcome == Outcome::Delivered {
            let sql = match target {
                Target::Funnel => {
                    "WITH changed AS (UPDATE conversion_events SET funnel_forwarded=TRUE WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed"
                }
                Target::Google => {
                    "WITH changed AS (UPDATE conversion_events SET google_forwarded=TRUE WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed"
                }
            };
            one(&mut conn, sql, &[Some(id)])?.ok_or(Error::Unavailable)?;
        }
        command(&mut conn, "COMMIT", Transaction::Idle)
    })();
    finish.map_err(|_| Error::OutcomeUnknown)?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };
    fn row() -> Object {
        let Value::Object(row)=json::parse(r#"{"id":"conversion-1","event_type":"signup","value_cents":"123","session_id":"s1","variant_ids":{"headline":"v1","cta":"v2"},"email":"user@example.invalid","gclid":null,"order_id":null}"#).unwrap() else {panic!()};
        row
    }
    #[test]
    fn translates_existing_web_contracts() {
        let mut row = row();
        let Value::Object(funnel) = payload(&row, Target::Funnel).unwrap().unwrap() else {
            panic!()
        };
        assert_eq!(funnel["eventType"], Value::String("signup_complete".into()));
        let Value::Array(variants) = &funnel["variantIds"] else {
            panic!()
        };
        assert_eq!(variants.len(), 2);
        assert!(variants.contains(&Value::String("v1".into())));
        let Value::Object(google) = payload(&row, Target::Google).unwrap().unwrap() else {
            panic!()
        };
        assert_eq!(google["orderId"], Value::String("conversion-1".into()));
        assert_eq!(json::encode(&google["valueDollars"]), "1.23");
        row.insert("event_type".into(), Value::String("trial_start".into()));
        assert!(payload(&row, Target::Funnel).unwrap().is_none());
        row.insert("email".into(), Value::Null);
        assert!(payload(&row, Target::Google).unwrap().is_none());
    }
    #[test]
    fn http_acknowledgements_require_successful_application_result() {
        for (target, status, response, expected) in [
            (
                Target::Funnel,
                200,
                r#"{"success":true}"#,
                Outcome::Delivered,
            ),
            (
                Target::Google,
                200,
                r#"{"success":true,"conversionsUploaded":1}"#,
                Outcome::Delivered,
            ),
            (
                Target::Google,
                200,
                r#"{"success":true,"conversionsUploaded":0}"#,
                Outcome::Unknown,
            ),
            (
                Target::Google,
                200,
                r#"{"success":false,"conversionsUploaded":0}"#,
                Outcome::Unknown,
            ),
            (Target::Funnel, 200, "invalid-json", Outcome::Unknown),
            (
                Target::Funnel,
                500,
                r#"{"success":false}"#,
                Outcome::Unknown,
            ),
            (
                Target::Funnel,
                400,
                r#"{"error":"invalid"}"#,
                Outcome::Rejected,
            ),
            (Target::Funnel, 302, "", Outcome::Unknown),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(3))
                .unwrap()
                .with_bearer("test-credential")
                .unwrap();
            let server = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(
                    line,
                    match target {
                        Target::Funnel => "POST /api/optimization/assemble HTTP/1.1\r\n",
                        Target::Google => "POST /api/google/conversions HTTP/1.1\r\n",
                    }
                );
                let mut length = 0;
                let mut auth = false;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.strip_prefix("Content-Length: ") {
                        length = n.trim().parse::<usize>().unwrap();
                    }
                    if line == "Authorization: Bearer test-credential\r\n" {
                        auth = true;
                    }
                }
                assert!(auth);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = json::parse(std::str::from_utf8(&body).unwrap()).unwrap();
                if target == Target::Google {
                    let Value::Object(body) = body else { panic!() };
                    assert_eq!(body["action"], Value::String("track".into()));
                }
                write!(reader.get_mut(),"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
            });
            let mut sender = LocalMarketing(client);
            assert_eq!(
                sender.send(target, &payload(&row(), target).unwrap().unwrap()),
                expected
            );
            server.join().unwrap();
        }
    }
}
