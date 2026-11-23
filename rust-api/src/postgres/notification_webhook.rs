//! Signed completion webhooks to explicitly configured local HTTP endpoints.
//! Remote HTTPS requires the pending TLS integration, never a silent downgrade.
use super::notifications::{Channel, Claim};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
use std::{
    net::SocketAddr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfiguration,
    InvalidPayload,
    DestinationMismatch,
    DeliveryFailed,
}
/// Deliberately no Debug: a signing secret and destination are held here.
pub struct Webhook {
    destination: String,
    path: String,
    client: LocalClient,
    secret: Vec<u8>,
}
impl Webhook {
    /// The literal loopback destination is operator configuration, not a URL
    /// chosen by a task. Persisted destinations must match it exactly.
    pub fn new(destination: &str, secret: &[u8]) -> Result<Self, Error> {
        let invalid = Error::InvalidConfiguration;
        if secret.is_empty() || secret.len() > 4096 || destination.len() > 4096 {
            return Err(invalid);
        }
        let rest = destination.strip_prefix("http://").ok_or(invalid)?;
        let (authority, tail) = rest.split_once('/').ok_or(invalid)?;
        let address: SocketAddr = authority.parse().map_err(|_| invalid)?;
        if !address.ip().is_loopback()
            || address.port() == 0
            || tail.bytes().any(|b| b <= 32 || b >= 127 || b == b'#')
        {
            return Err(invalid);
        }
        let path = format!("/{tail}");
        if path.starts_with("//") {
            return Err(invalid);
        }
        let client = LocalClient::new(address, Duration::from_secs(10)).map_err(|_| invalid)?;
        Ok(Self {
            destination: destination.into(),
            path,
            client,
            secret: secret.into(),
        })
    }
    pub fn send(&self, claim: &Claim) -> Result<(), Error> {
        if claim.channel() != Channel::Webhook {
            return Err(Error::DestinationMismatch);
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::InvalidPayload)?
            .as_secs();
        self.send_fields(
            claim.destination(),
            claim.run_id(),
            claim.payload(),
            timestamp,
        )
    }
    fn send_fields(
        &self,
        destination: &str,
        run: &str,
        payload: &Object,
        timestamp: u64,
    ) -> Result<(), Error> {
        if destination != self.destination {
            return Err(Error::DestinationMismatch);
        }
        let body = body(run, payload, timestamp)?;
        let response = self
            .client
            .post_signed_json(&self.path, body.as_bytes(), &self.secret, timestamp)
            .map_err(|_| Error::DeliveryFailed)?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(Error::DeliveryFailed)
        }
    }
}
fn body(run: &str, payload: &Object, seconds: u64) -> Result<String, Error> {
    let string = |name: &str| match payload.get(name) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.as_str()),
        _ => Err(Error::InvalidPayload),
    };
    let status = string("status")?;
    let event = match status {
        "completed" => "task_completed",
        "failed" => "task_failed",
        "needs_input" => "task_needs_input",
        _ => return Err(Error::InvalidPayload),
    };
    if run.is_empty() || run.len() > 1024 {
        return Err(Error::InvalidPayload);
    }
    let optional = |name: &str| match payload.get(name) {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(s)) => Ok(Value::String(s.clone())),
        _ => Err(Error::InvalidPayload),
    };
    // Preserve the legacy JSON field names, with a single timestamp shared by
    // the signed body and header. The request body is serialized exactly once.
    let timestamp = Timestamp::from_epoch_seconds(seconds as f64)
        .map_err(|_| Error::InvalidPayload)?
        .isoformat();
    let value = Value::Object(Object::from([
        ("event".into(), Value::String(event.into())),
        ("run_id".into(), Value::String(run.into())),
        ("task_id".into(), Value::String(string("task_id")?.into())),
        ("status".into(), Value::String(status.into())),
        ("result".into(), optional("result_summary")?),
        ("error".into(), optional("last_error")?),
        ("timestamp".into(), Value::String(timestamp)),
    ]));
    let body = json::encode(&value);
    if body.len() > 1024 * 1024 {
        return Err(Error::InvalidPayload);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        thread,
    };
    fn payload() -> Object {
        Object::from([
            ("task_id".into(), Value::String("t".into())),
            ("status".into(), Value::String("completed".into())),
            (
                "result_summary".into(),
                Value::String("done λ\nquote\"".into()),
            ),
        ])
    }
    #[test]
    fn exact_wire_body_signature_and_failure_statuses() {
        // Digest independently computed with Node's crypto HMAC-SHA256.
        const EXPECTED: &str = r#"{"event":"task_completed","run_id":"r","task_id":"t","status":"completed","result":"done λ\nquote\"","error":null,"timestamp":"2026-01-01T00:00:00+00:00"}"#;
        for status in [200, 204, 302, 400, 500] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let destination = format!("http://{}/events?test=1", listener.local_addr().unwrap());
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let request = crate::http::read_request(&mut BufReader::new(&mut stream)).unwrap();
                assert_eq!(request.target, "/events?test=1");
                assert_eq!(request.method, "POST");
                assert_eq!(request.body, EXPECTED.as_bytes());
                assert_eq!(
                    request
                        .header_values("X-CodeTether-Signature")
                        .collect::<Vec<_>>(),
                    vec![
                        b"sha256=5091ed2ffb44aa0aec46657faedbf465484b96182dbfc55bf1d4d508b957ca10"
                            .as_slice()
                    ]
                );
                assert_eq!(
                    request
                        .header_values("X-CodeTether-Timestamp")
                        .collect::<Vec<_>>(),
                    vec![b"1767225600".as_slice()]
                );
                assert_eq!(request.header_values("Authorization").count(), 0);
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            });
            let sender = Webhook::new(&destination, b"test-signing-secret").unwrap();
            let result = sender.send_fields(&destination, "r", &payload(), 1767225600);
            assert_eq!(
                result,
                if status < 300 {
                    Ok(())
                } else {
                    Err(Error::DeliveryFailed)
                }
            );
            server.join().unwrap();
        }
    }
    #[test]
    fn configured_destinations_and_payloads_fail_closed() {
        for destination in [
            "https://127.0.0.1:1234/hook",
            "http://example.test/hook",
            "http://192.0.2.1:1234/hook",
            "http://user@127.0.0.1:1234/hook",
            "http://127.0.0.1:0/hook",
            "http://127.0.0.1:1234//hook",
            "http://127.0.0.1:1234/hook#fragment",
            "http://127.0.0.1:1234/hook\r\nInjected: true",
        ] {
            assert!(
                matches!(
                    Webhook::new(destination, b"secret"),
                    Err(Error::InvalidConfiguration)
                ),
                "{destination}"
            );
        }
        let destination = "http://127.0.0.1:1/hook";
        assert!(Webhook::new(destination, b"").is_err());
        assert!(Webhook::new(destination, &vec![0; 4097]).is_err());
        assert!(Webhook::new("http://[::1]:1234/hook", b"secret").is_ok());
        let sender = Webhook::new(destination, b"secret").unwrap();
        assert_eq!(
            sender.send_fields("http://127.0.0.1:1/other", "r", &payload(), 1767225600),
            Err(Error::DestinationMismatch)
        );
        assert_eq!(
            sender.send_fields(destination, "r", &Object::new(), 1767225600),
            Err(Error::InvalidPayload)
        );
        assert_eq!(
            sender.send_fields(destination, "r", &payload(), u64::MAX),
            Err(Error::InvalidPayload)
        );
        assert_eq!(
            sender.send_fields(destination, "r", &payload(), 1767225600),
            Err(Error::DeliveryFailed)
        );
    }
}
