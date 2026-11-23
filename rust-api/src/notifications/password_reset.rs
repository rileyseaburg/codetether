//! Reset emails through an explicit loopback SendGrid-compatible gateway.
//! The caller must journal its attempt and verify the token is still current.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Rejected,
    OutcomeUnknown,
}
pub struct Sender {
    client: LocalClient,
    from: String,
    reset_url: String,
}
impl Sender {
    pub fn new(address: SocketAddr, key: &str, from: &str, reset_url: &str) -> Result<Self, Error> {
        super::email::address(from).map_err(|_| Error::Invalid)?;
        if address.port() == 0 || !valid_url(reset_url) {
            return Err(Error::Invalid);
        }
        let client = LocalClient::new(address, Duration::from_secs(15))
            .and_then(|c| c.with_bearer(key))
            .map_err(|_| Error::Invalid)?;
        Ok(Self {
            client,
            from: from.into(),
            reset_url: reset_url.into(),
        })
    }
    pub(crate) fn policy_resource(&self) -> Object {
        Object::from([
            (
                "gateway".into(),
                Value::String(self.client.address().to_string()),
            ),
            ("from_email".into(), Value::String(self.from.clone())),
            ("reset_url".into(), Value::String(self.reset_url.clone())),
        ])
    }
    /// Exactly one POST, after live authorization. Success means provider
    /// acceptance (202), not delivery to an inbox. Never follows or retries.
    pub fn send(
        &self,
        recipient: &str,
        token: &str,
        delivery: &str,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<(), Error> {
        let body = self.body(recipient, token, delivery)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = self.client.post_json("/v3/mail/send", body.as_bytes());
        if !authorize() {
            return Err(Error::OutcomeUnknown);
        }
        match response {
            Ok(r) if r.status == 202 => Ok(()),
            Ok(r) if (400..500).contains(&r.status) => Err(Error::Rejected),
            _ => Err(Error::OutcomeUnknown),
        }
    }
    fn body(&self, recipient: &str, token: &str, delivery: &str) -> Result<String, Error> {
        super::email::address(recipient).map_err(|_| Error::Invalid)?;
        if token.len() != 64
            || !token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || delivery.is_empty()
            || delivery.len() > 128
            || !delivery
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(Error::Invalid);
        }
        let object = |pairs: Vec<(&str, Value)>| {
            Value::Object(
                pairs
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect::<Object>(),
            )
        };
        let email = |s: &str| object(vec![("email", Value::String(s.into()))]);
        let disabled = || object(vec![("enable", Value::Bool(false))]);
        let body = object(vec![
            ("from", email(&self.from)),
            (
                "personalizations",
                Value::Array(vec![object(vec![(
                    "to",
                    Value::Array(vec![email(recipient)]),
                )])]),
            ),
            (
                "subject",
                Value::String("Reset your CodeTether password".into()),
            ),
            (
                "content",
                Value::Array(vec![object(vec![
                    ("type", Value::String("text/plain".into())),
                    (
                        "value",
                        Value::String(format!(
                            "Reset your CodeTether password:\n\n{}?token={}\n\nThis link expires one hour after it was requested. If you did not request a password reset, you can ignore this email.\n",
                            self.reset_url, token
                        )),
                    ),
                ])]),
            ),
            (
                "custom_args",
                object(vec![(
                    "codetether_reset_delivery",
                    Value::String(delivery.into()),
                )]),
            ),
            (
                "tracking_settings",
                object(vec![
                    (
                        "click_tracking",
                        object(vec![
                            ("enable", Value::Bool(false)),
                            ("enable_text", Value::Bool(false)),
                        ]),
                    ),
                    ("open_tracking", disabled()),
                    ("subscription_tracking", disabled()),
                    ("ganalytics", disabled()),
                ]),
            ),
        ]);
        Ok(json::encode(&body))
    }
}
fn valid_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if url.len() > 2048 {
        return false;
    }
    let Some((host, path)) = rest.split_once('/') else {
        return false;
    };
    if path.is_empty()
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b))
    {
        return false;
    }
    let host = if let Some((host, port)) = host.split_once(':') {
        if !port.bytes().all(|b| b.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|p| p > 0) {
            return false;
        }
        host
    } else {
        host
    };
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        thread,
    };
    #[test]
    fn bounded_config_and_input_cannot_redirect_or_inject() {
        for url in [
            "http://app.test/reset",
            "https://user@app.test/reset",
            "https://app.test/reset?next=other",
            "https://app.test/reset#fragment",
            "https://app.test:0/reset",
            "https://app.test/reset\r\n",
            "https://app.test/",
        ] {
            assert!(!valid_url(url), "{url}");
        }
        assert!(valid_url("https://192.168.50.101:3004/reset-password"));
        assert!(
            Sender::new(
                "192.0.2.1:80".parse().unwrap(),
                "key",
                "from@example.test",
                "https://app.test/reset"
            )
            .is_err()
        );
        let s = Sender::new(
            "127.0.0.1:1".parse().unwrap(),
            "key",
            "from@example.test",
            "https://app.test/reset",
        )
        .unwrap();
        assert_eq!(
            s.send("to@example.test", &"a".repeat(64), "delivery", || false),
            Err(Error::Forbidden)
        );
        assert!(
            s.body("to@example.test\r\nBcc: other", &"a".repeat(64), "delivery")
                .is_err()
        );
        assert!(
            s.body("to@example.test", "not-a-token", "delivery")
                .is_err()
        );
    }
    #[test]
    fn sends_one_untracked_message_and_reports_uncertainty() {
        for (status, revoke, expected) in [
            (202, false, Ok(())),
            (0, false, Err(Error::OutcomeUnknown)),
            (400, false, Err(Error::Rejected)),
            (429, false, Err(Error::Rejected)),
            (500, false, Err(Error::OutcomeUnknown)),
            (302, false, Err(Error::OutcomeUnknown)),
            (202, true, Err(Error::OutcomeUnknown)),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let s = Sender::new(
                listener.local_addr().unwrap(),
                "synthetic-key",
                "from@example.test",
                "https://app.test/reset-password",
            )
            .unwrap();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let request = crate::http::read_request(&mut BufReader::new(&mut stream)).unwrap();
                assert_eq!(request.method, "POST");
                assert_eq!(request.target, "/v3/mail/send");
                assert_eq!(
                    request.header_values("authorization").next(),
                    Some(b"Bearer synthetic-key".as_slice())
                );
                let Value::Object(body) =
                    json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                else {
                    panic!()
                };
                assert_eq!(body["tracking_settings"],json::parse(r#"{"click_tracking":{"enable":false,"enable_text":false},"open_tracking":{"enable":false},"subscription_tracking":{"enable":false},"ganalytics":{"enable":false}}"#).unwrap());
                assert_eq!(
                    body["custom_args"],
                    json::parse(r#"{"codetether_reset_delivery":"delivery-1"}"#).unwrap()
                );
                assert!(json::encode(&body["content"]).contains(&format!(
                    "https://app.test/reset-password?token={}",
                    "a".repeat(64)
                )));
                if status == 0 {
                    return;
                }
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            });
            let mut checks = 0;
            assert_eq!(
                s.send("to@example.test", &"a".repeat(64), "delivery-1", || {
                    checks += 1;
                    !revoke || checks == 1
                }),
                expected
            );
            server.join().unwrap();
        }
    }
}
