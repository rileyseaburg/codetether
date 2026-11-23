//! Stripe Billing Meter Events wire contract. No SDK, network I/O, or automatic retries.
//! Callers must durably allocate the event identifier before invoking a transport.
use crate::json::{self, Value};
pub const PATH: &str = "/v1/billing/meter_events";
pub const API_VERSION: &str = "2026-11-18.endive";
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Rejected(u16),
    OutcomeUnknown,
}
pub struct Event {
    name: String,
    customer: String,
    identifier: String,
    value: String,
    timestamp: i64,
}
pub struct Request<'a> {
    pub path: &'static str,
    pub api_version: &'static str,
    pub content_type: &'static str,
    pub idempotency_key: &'a str,
    pub body: String,
}
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}
pub trait Transport {
    /// Authenticate against the configured Stripe account over verified TLS.
    /// Do not follow redirects or retry internally. Failure may follow remote acceptance.
    fn post(&mut self, request: Request<'_>) -> Result<Response, Error>;
}
/// Sends only meter-event requests to the explicitly configured loopback TLS gateway.
/// The gateway authenticates to Stripe and must preserve the pinned API version.
pub struct Gateway(pub crate::http::client::LocalClient);
impl Transport for Gateway {
    fn post(&mut self, request: Request<'_>) -> Result<Response, Error> {
        if request.path != PATH
            || request.api_version != API_VERSION
            || request.content_type != "application/x-www-form-urlencoded"
        {
            return Err(Error::Invalid);
        }
        let response = self
            .0
            .post_versioned_form(
                request.path,
                request.body.as_bytes(),
                request.idempotency_key,
                request.api_version,
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        Ok(Response {
            status: response.status,
            body: response.body,
        })
    }
}
/// Acknowledges ingestion only; Stripe processes meter events asynchronously.
#[derive(Debug, PartialEq, Eq)]
pub struct Accepted {
    pub identifier: String,
}
impl Event {
    /// Use a meter whose value unit is cents and whose price is $0.01 per unit.
    /// Fractional cents remain exact, avoiding the legacy reporter's floor division.
    pub fn new(
        name: &str,
        customer: &str,
        identifier: &str,
        micro_cents: i64,
        timestamp: i64,
        now: i64,
    ) -> Result<Self, Error> {
        let valid = |s: &str, max: usize| {
            !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
        };
        if !valid(name, 100)
            || !valid(customer, 255)
            || !customer.starts_with("cus_")
            || customer.len() == 4
            || !valid(identifier, 100)
            || micro_cents <= 0
            || timestamp < 0
            || now < 0
        {
            return Err(Error::Invalid);
        }
        let age = i128::from(now) - i128::from(timestamp);
        if !(-300..=35 * 24 * 60 * 60).contains(&age) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            name: name.into(),
            customer: customer.into(),
            identifier: identifier.into(),
            value: format!("{}.{:04}", micro_cents / 10000, micro_cents % 10000),
            timestamp,
        })
    }
    pub fn request(&self) -> Request<'_> {
        let values = [
            ("event_name", self.name.clone()),
            ("identifier", self.identifier.clone()),
            ("timestamp", self.timestamp.to_string()),
            ("payload[stripe_customer_id]", self.customer.clone()),
            ("payload[value]", self.value.clone()),
        ];
        Request {
            path: PATH,
            api_version: API_VERSION,
            content_type: "application/x-www-form-urlencoded",
            idempotency_key: &self.identifier,
            body: values
                .iter()
                .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
                .collect::<Vec<_>>()
                .join("&"),
        }
    }
    pub fn submit(&self, transport: &mut impl Transport) -> Result<Accepted, Error> {
        let response = transport
            .post(self.request())
            .map_err(|_| Error::OutcomeUnknown)?;
        self.acknowledge(response)
    }
    /// Validate an acknowledgement obtained from the configured Stripe account.
    /// This performs no I/O and may be used to reconcile a previously sent event.
    pub fn acknowledge(&self, response: Response) -> Result<Accepted, Error> {
        if !(200..300).contains(&response.status) {
            return Err(Error::Rejected(response.status));
        }
        if response.body.len() > 65536 {
            return Err(Error::OutcomeUnknown);
        }
        let Value::Object(fields) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::OutcomeUnknown)?)
                .map_err(|_| Error::OutcomeUnknown)?
        else {
            return Err(Error::OutcomeUnknown);
        };
        let expected = [
            ("object", "billing.meter_event"),
            ("event_name", &self.name),
            ("identifier", &self.identifier),
        ];
        if expected
            .iter()
            .any(|(k, v)| fields.get(*k) != Some(&Value::String((*v).into())))
        {
            return Err(Error::OutcomeUnknown);
        }
        if fields.get("timestamp") != Some(&Value::from(self.timestamp)) {
            return Err(Error::OutcomeUnknown);
        }
        let Some(Value::Object(payload)) = fields.get("payload") else {
            return Err(Error::OutcomeUnknown);
        };
        if payload.get("stripe_customer_id") != Some(&Value::String(self.customer.clone()))
            || payload.get("value") != Some(&Value::String(self.value.clone()))
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(Accepted {
            identifier: self.identifier.clone(),
        })
    }
}
fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_fractional_cents_and_stable_encoded_identity() {
        let event = Event::new("tokens & tools", "cus_test", "batch/1", 12345, 1000, 1000).unwrap();
        let first = event.request();
        let second = event.request();
        assert_eq!(first.body, second.body);
        assert_eq!(first.idempotency_key, "batch/1");
        assert_eq!(
            first.body,
            "event_name=tokens%20%26%20tools&identifier=batch%2F1&timestamp=1000&payload%5Bstripe_customer_id%5D=cus_test&payload%5Bvalue%5D=1.2345"
        );
        assert!(
            Event::new("n", "cus_a", "id", 1, 1000, 1000)
                .unwrap()
                .request()
                .body
                .ends_with("0.0001")
        );
        assert!(
            Event::new("n", "cus_a", "id", i64::MAX, 1000, 1000)
                .unwrap()
                .request()
                .body
                .ends_with("922337203685477.5807")
        );
    }
    #[test]
    fn rejects_invalid_inputs_and_old_or_future_events() {
        for amount in [0, -1] {
            assert!(Event::new("n", "cus_a", "id", amount, 1000, 1000).is_err());
        }
        for (stamp, now) in [(0, 3024001), (1301, 1000), (-1, 0), (0, -1)] {
            assert!(Event::new("n", "cus_a", "id", 1, stamp, now).is_err());
        }
        assert!(Event::new("n", "cus_a", "id", 1, 0, 3024000).is_ok());
        assert!(Event::new("n", "cus_a", "id", 1, 1300, 1000).is_ok());
        assert!(Event::new("n\n", "cus_a", "id", 1, 1000, 1000).is_err());
        assert!(Event::new("n", "sub_a", "id", 1, 1000, 1000).is_err());
    }
    struct Fake {
        status: u16,
        body: &'static str,
        calls: usize,
    }
    impl Transport for Fake {
        fn post(&mut self, request: Request<'_>) -> Result<Response, Error> {
            self.calls += 1;
            assert_eq!(request.api_version, API_VERSION);
            Ok(Response {
                status: self.status,
                body: self.body.as_bytes().to_vec(),
            })
        }
    }
    #[test]
    fn only_matching_acknowledgements_are_accepted_and_never_retries() {
        let event = Event::new("n", "cus_a", "id", 10000, 1000, 1000).unwrap();
        let mut fake = Fake {
            status: 200,
            body: r#"{"object":"billing.meter_event","event_name":"n","identifier":"id","timestamp":1000,"payload":{"stripe_customer_id":"cus_a","value":"1.0000"}}"#,
            calls: 0,
        };
        assert_eq!(
            event.submit(&mut fake),
            Ok(Accepted {
                identifier: "id".into()
            })
        );
        assert_eq!(fake.calls, 1);
        fake.body = r#"{"object":"billing.meter_event","event_name":"n","identifier":"other"}"#;
        assert_eq!(event.submit(&mut fake), Err(Error::OutcomeUnknown));
        assert_eq!(fake.calls, 2);
        fake.status = 429;
        assert_eq!(event.submit(&mut fake), Err(Error::Rejected(429)));
        assert_eq!(fake.calls, 3);
    }
}
