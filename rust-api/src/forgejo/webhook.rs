//! Forgejo/Gitea signed PR events. Routing configuration never comes from payloads.
use crate::{
    hash,
    http::Request,
    json::{self, Object, Value},
};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Signature,
    Invalid,
    Limit,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Reconcile,
    Retry,
    Close,
}
impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Reconcile => "reconcile",
            Self::Retry => "retry",
            Self::Close => "close",
        }
    }
}
/// Constructible only by authenticated parsing. The digest covers exact body bytes,
/// not the unsigned delivery identifier; changing that header cannot bypass deduplication.
pub struct Event {
    repository: String,
    number: u64,
    action: Action,
    digest: String,
}
impl Event {
    pub fn repository(&self) -> &str {
        &self.repository
    }
    pub fn number(&self) -> u64 {
        self.number
    }
    pub fn action(&self) -> Action {
        self.action
    }
    pub fn digest(&self) -> &str {
        &self.digest
    }
}
pub(crate) fn header<'a>(request: &'a Request, names: &[&str]) -> Result<&'a str, Error> {
    let mut result = None;
    for name in names {
        let mut found = request
            .headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case(name));
        if let Some(value) = found.next() {
            if found.next().is_some() {
                return Err(Error::Invalid);
            }
            let text = std::str::from_utf8(&value.value).map_err(|_| Error::Invalid)?;
            if result.is_some_and(|old| old != text) {
                return Err(Error::Invalid);
            }
            result = Some(text);
        }
    }
    result.ok_or(Error::Invalid)
}
fn object<'a>(root: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match root.get(key) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Invalid),
    }
}
fn text<'a>(root: &'a Object, key: &str) -> Result<&'a str, Error> {
    match root.get(key) {
        Some(Value::String(v)) => Ok(v),
        _ => Err(Error::Invalid),
    }
}
fn number(value: Option<&Value>) -> Result<u64, Error> {
    let Some(Value::Number(n)) = value else {
        return Err(Error::Invalid);
    };
    let n = n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?;
    if n == 0 || n > i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    Ok(n)
}
/// Shared signature verification for PR and workflow-control deliveries.
pub(crate) fn verify_signature(request: &Request, secret: &[u8]) -> Result<(), Error> {
    if secret.is_empty() || secret.len() > 4096 {
        return Err(Error::Configuration);
    }
    if request.body.len() > 1024 * 1024 {
        return Err(Error::Limit);
    }
    if request.method != "POST" {
        return Err(Error::Invalid);
    }
    let signature = header(request, &["x-forgejo-signature", "x-gitea-signature"])?;
    let signature = signature.strip_prefix("sha256=").unwrap_or(signature);
    if signature.len() != 64 {
        return Err(Error::Signature);
    }
    let mut supplied = [0_u8; 32];
    for (i, pair) in signature.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let digit = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        };
        supplied[i] = digit(pair[0]).ok_or(Error::Signature)? * 16
            + digit(pair[1]).ok_or(Error::Signature)?;
    }
    let expected = hash::hmac(secret, &request.body);
    let mut difference = 0_u8;
    for i in 0..32 {
        difference |= std::hint::black_box(supplied[i] ^ expected[i]);
    }
    if difference != 0 {
        return Err(Error::Signature);
    }
    Ok(())
}

/// Parse a PR delivery only after authenticating its exact body bytes.
pub fn verify(request: &Request, secret: &[u8]) -> Result<Option<Event>, Error> {
    verify_signature(request, secret)?;
    let event = header(request, &["x-forgejo-event", "x-gitea-event"])?;
    let Value::Object(root) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    if !matches!(
        event,
        "pull_request" | "pull_request_sync" | "pull_request_review_request"
    ) {
        return Ok(None);
    }
    let action = match text(&root, "action")? {
        "opened" | "synchronize" | "synchronized" | "reopened" | "ready_for_review" => {
            Action::Reconcile
        }
        "review_requested" => Action::Retry,
        "closed" => Action::Close,
        _ => return Ok(None),
    };
    if action == Action::Retry {
        let actor = text(object(&root, "sender")?, "login")?;
        if ["codetether-bot", "codetether", "spotless-agent"]
            .iter()
            .any(|bot| actor.eq_ignore_ascii_case(bot))
        {
            return Ok(None);
        }
    }
    let repository = text(object(&root, "repository")?, "full_name")?;
    let pr = object(&root, "pull_request")?;
    let number = number(pr.get("number").or_else(|| root.get("number")))?;
    if let Some(outer) = root.get("number")
        && self::number(Some(outer))? != number
    {
        return Err(Error::Invalid);
    }
    super::owner_identity::identities(repository, number, &"0".repeat(40))
        .map_err(|_| Error::Invalid)?;
    Ok(Some(Event {
        repository: repository.into(),
        number,
        action,
        digest: super::review_evidence::digest(&request.body),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Header;
    const BODY: &str = r#"{"action":"opened","repository":{"full_name":"owner/repo"},"pull_request":{"number":9}}"#;
    fn request(body: &str) -> Request {
        Request {
            method: "POST".into(),
            target: "/v1/webhooks/forgejo".into(),
            headers: vec![
                Header {
                    name: "X-Forgejo-Event".into(),
                    value: "pull_request".into(),
                },
                Header {
                    name: "X-Forgejo-Signature".into(),
                    value: hash::hmac(b"synthetic-webhook-secret", body.as_bytes())
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>()
                        .into_bytes(),
                },
            ],
            body: body.as_bytes().to_vec(),
            trailers: vec![],
        }
    }
    #[test]
    fn authenticates_exact_bytes_and_rejects_ambiguous_headers() {
        let mut r = request(BODY);
        let e = verify(&r, b"synthetic-webhook-secret").unwrap().unwrap();
        assert_eq!(
            (e.repository(), e.number(), e.action()),
            ("owner/repo", 9, Action::Reconcile)
        );
        r.body.push(b' ');
        assert!(matches!(
            verify(&r, b"synthetic-webhook-secret"),
            Err(Error::Signature)
        ));
        let mut r = request(BODY);
        r.headers.push(r.headers[0].clone());
        assert!(matches!(
            verify(&r, b"synthetic-webhook-secret"),
            Err(Error::Invalid)
        ));
        let mut r = request(BODY);
        r.headers.push(Header {
            name: "X-Gitea-Event".into(),
            value: "ping".into(),
        });
        assert!(matches!(
            verify(&r, b"synthetic-webhook-secret"),
            Err(Error::Invalid)
        ));
        assert!(matches!(
            verify(&request(BODY), b""),
            Err(Error::Configuration)
        ));
    }
    #[test]
    fn actions_bot_filter_numbers_and_gitea_compatibility() {
        for (action, expected) in [
            ("opened", Action::Reconcile),
            ("synchronize", Action::Reconcile),
            ("synchronized", Action::Reconcile),
            ("reopened", Action::Reconcile),
            ("ready_for_review", Action::Reconcile),
            ("closed", Action::Close),
        ] {
            let mut r = request(&BODY.replace("opened", action));
            for h in &mut r.headers {
                h.name = h.name.replace("Forgejo", "Gitea");
            }
            assert_eq!(
                verify(&r, b"synthetic-webhook-secret")
                    .unwrap()
                    .unwrap()
                    .action(),
                expected
            );
        }
        for actor in ["codetether-bot", "CodeTether", "SPOTLESS-AGENT"] {
            let body = BODY.replace(
                "\"action\":\"opened\"",
                &format!("\"action\":\"review_requested\",\"sender\":{{\"login\":\"{actor}\"}}"),
            );
            assert!(
                verify(&request(&body), b"synthetic-webhook-secret")
                    .unwrap()
                    .is_none()
            );
        }
        let body = BODY.replace(
            "\"action\":\"opened\"",
            "\"action\":\"review_requested\",\"sender\":{\"login\":\"riley\"}",
        );
        assert_eq!(
            verify(&request(&body), b"synthetic-webhook-secret")
                .unwrap()
                .unwrap()
                .action(),
            Action::Retry
        );
        for body in [
            BODY.replace(":9", ":0"),
            BODY.replace(":9", ":9.1"),
            BODY.replace("owner/repo", "owner/../repo"),
            BODY.replace("\"action\"", "\"number\":10,\"action\""),
        ] {
            assert!(verify(&request(&body), b"synthetic-webhook-secret").is_err());
        }
    }
}
