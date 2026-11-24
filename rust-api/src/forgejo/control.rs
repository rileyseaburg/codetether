//! Authenticated Forgejo workflow controls. Parsing grants no tenant authority.
use super::{review_evidence, webhook};
use crate::{
    http::Request,
    json::{self, Object, Value},
    temporal::{ControlAction, ControlSignal},
};

pub const PATH: &str = "/v1/webhooks/forgejo/agent-control";
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Request(webhook::Error),
    Invalid,
    Expired,
}
/// Only authenticated parsing can construct a control. The consumer must resolve
/// the task from trusted configuration/storage and fence retry execution ownership.
pub struct Control {
    task: u64,
    action: ControlAction,
    requested_by: String,
    request_id: String,
    digest: String,
    issued_at: u64,
}
impl Control {
    pub fn task(&self) -> u64 {
        self.task
    }
    pub fn request_id(&self) -> &str {
        &self.request_id
    }
    pub fn digest(&self) -> &str {
        &self.digest
    }
    pub fn issued_at(&self) -> u64 {
        self.issued_at
    }
    pub fn signal(&self) -> ControlSignal<'_> {
        ControlSignal {
            action: self.action,
            requested_by: &self.requested_by,
        }
    }
}
fn positive(root: &Object, name: &str) -> Result<u64, Error> {
    let Some(Value::Number(value)) = root.get(name) else {
        return Err(Error::Invalid);
    };
    let number = value.as_str().parse::<u64>().map_err(|_| Error::Invalid)?;
    if number == 0 || number > i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    Ok(number)
}
fn optional_text<'a>(root: &'a Object, name: &str, max: usize) -> Result<&'a str, Error> {
    match root.get(name) {
        None => Ok(""),
        Some(Value::String(value))
            if value.len() <= max && !value.chars().any(char::is_control) =>
        {
            Ok(value)
        }
        _ => Err(Error::Invalid),
    }
}
/// `now` is the server's Unix timestamp, never a value supplied by the sender.
/// Signed deliveries retain the existing five-minute clock tolerance. This is
/// not replay prevention: durable admission must deduplicate the request ID and
/// reject reuse for a different intent before making an external mutation.
pub fn verify(request: &Request, secret: &[u8], now: u64) -> Result<Control, Error> {
    if request.target != PATH {
        return Err(Error::Invalid);
    }
    if request.body.len() > 16 * 1024 {
        return Err(Error::Request(webhook::Error::Limit));
    }
    webhook::verify_signature(request, secret).map_err(Error::Request)?;
    let Value::Object(root) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    let issued_at = positive(&root, "issued_at")?;
    if now.abs_diff(issued_at) > 300 {
        return Err(Error::Expired);
    }
    let task = positive(&root, "task_id")?;
    let action = match root.get("action") {
        Some(Value::String(value)) if value == "cancel" => ControlAction::Cancel,
        Some(Value::String(value)) if value == "retry" => ControlAction::Retry,
        _ => return Err(Error::Invalid),
    };
    let requested_by = optional_text(&root, "requested_by", 1024)?.to_owned();
    let digest = review_evidence::digest(&request.body);
    let id = optional_text(&root, "request_id", 255)?;
    let request_id = if id.is_empty() {
        // Old producers may omit this field. Exact signed retransmissions still
        // get a stable ID, independently of unsigned delivery headers.
        format!("forgejo-control-{digest}")
    } else {
        if matches!(id, "." | "..")
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(Error::Invalid);
        }
        id.to_owned()
    };
    Ok(Control {
        task,
        action,
        requested_by,
        request_id,
        digest,
        issued_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hash, http::Header};
    const BODY: &str = r#"{"action":"retry","task_id":42,"issued_at":1000,"requested_by":"riley","request_id":"control-42"}"#;
    fn request(body: &str) -> Request {
        Request {
            method: "POST".into(),
            target: PATH.into(),
            trailers: vec![],
            headers: vec![Header {
                name: "X-Forgejo-Signature".into(),
                value: hash::hmac(b"test-secret", body.as_bytes())
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
                    .into_bytes(),
            }],
            body: body.as_bytes().to_vec(),
        }
    }
    #[test]
    fn signed_controls_preserve_contract_and_clock_boundaries() {
        for action in ["retry", "cancel"] {
            for now in [700, 1000, 1300] {
                let control = verify(
                    &request(&BODY.replace("retry", action)),
                    b"test-secret",
                    now,
                )
                .unwrap();
                assert_eq!(control.task(), 42);
                assert_eq!(control.request_id(), "control-42");
                assert_eq!(control.issued_at(), 1000);
                assert_eq!(control.signal().requested_by, "riley");
                assert!(matches!(
                    (action, control.signal().action),
                    ("retry", ControlAction::Retry) | ("cancel", ControlAction::Cancel)
                ));
            }
        }
        for now in [699, 1301, u64::MAX] {
            assert!(matches!(
                verify(&request(BODY), b"test-secret", now),
                Err(Error::Expired)
            ));
        }
    }
    #[test]
    fn signature_covers_bytes_and_ambiguous_headers_are_rejected() {
        let mut r = request(BODY);
        r.body.push(b' ');
        assert!(matches!(
            verify(&r, b"test-secret", 1000),
            Err(Error::Request(webhook::Error::Signature))
        ));
        let mut r = request(BODY);
        r.headers.push(r.headers[0].clone());
        assert!(verify(&r, b"test-secret", 1000).is_err());
        let mut r = request(BODY);
        r.headers[0].name = "X-Gitea-Signature".into();
        assert!(verify(&r, b"test-secret", 1000).is_ok());
        r.headers[0].value.splice(..0, b"sha256=".iter().copied());
        assert!(verify(&r, b"test-secret", 1000).is_ok());
    }
    #[test]
    fn signed_invalid_inputs_do_not_become_controls() {
        for body in [
            "null".into(),
            BODY.replace("\"retry\"", "\"delete\""),
            BODY.replace(":42", ":0"),
            BODY.replace(":42", ":-1"),
            BODY.replace(":42", ":42.0"),
            BODY.replace(":42", ":\"42\""),
            BODY.replace(":42", ":9223372036854775808"),
            BODY.replace(":1000", ":true"),
            BODY.replace("control-42", "../other"),
            BODY.replace("riley", "riley\\nadmin"),
            BODY.replace("control-42", &"a".repeat(256)),
            BODY.replace("riley", &"a".repeat(1025)),
            BODY.replace("\"task_id\":42", "\"task_id\":42,\"task_id\":43"),
        ] {
            assert!(matches!(
                verify(&request(&body), b"test-secret", 1000),
                Err(Error::Invalid)
            ));
        }
        let mut r = request(BODY);
        r.method = "GET".into();
        assert!(verify(&r, b"test-secret", 1000).is_err());
        r = request(BODY);
        r.target.push_str("?task_id=7");
        assert!(verify(&r, b"test-secret", 1000).is_err());
        assert!(verify(&request(BODY), b"", 1000).is_err());
        assert!(matches!(
            verify(&request(&"x".repeat(16385)), b"test-secret", 1000),
            Err(Error::Request(webhook::Error::Limit))
        ));
    }
    #[test]
    fn legacy_requests_get_stable_ids_independent_of_delivery_headers() {
        let body = r#"{"action":"cancel","task_id":42,"issued_at":1000}"#;
        let mut r = request(body);
        let first = verify(&r, b"test-secret", 1000).unwrap();
        assert!(first.request_id().starts_with("forgejo-control-"));
        assert_eq!(first.signal().requested_by, "");
        r.headers.push(Header {
            name: "X-Forgejo-Delivery".into(),
            value: b"different-delivery".to_vec(),
        });
        let repeated = verify(&r, b"test-secret", 1001).unwrap();
        assert_eq!(first.request_id(), repeated.request_id());
        assert_eq!(first.digest(), repeated.digest());
        let changed = verify(
            &request(&body.replace("cancel", "retry")),
            b"test-secret",
            1000,
        )
        .unwrap();
        assert_ne!(first.request_id(), changed.request_id());
    }
}
