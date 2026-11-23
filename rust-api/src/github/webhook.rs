//! Verify exact request bytes before decoding GitHub webhook JSON.
use crate::{
    hash,
    http::Request,
    json::{self, Object, Value},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Signature,
    Invalid,
    Limit,
}

/// The body is authenticated; GitHub's event header is only a dispatch hint.
/// Consumers must validate its payload schema and configured installation/repository
/// binding. Neither this envelope nor a delivery ID authorizes task creation.
pub struct Envelope {
    event: String,
    payload: Object,
    digest: [u8; 32],
}
impl Envelope {
    pub fn event_hint(&self) -> &str {
        &self.event
    }
    pub fn payload(&self) -> &Object {
        &self.payload
    }
    /// Stable across changes to unsigned delivery and event headers.
    pub fn body_digest(&self) -> &[u8; 32] {
        &self.digest
    }
}
fn header<'a>(request: &'a Request, name: &'a str) -> Result<&'a str, Error> {
    let mut values = request.header_values(name);
    let value = values.next().ok_or(Error::Invalid)?;
    if values.next().is_some()
        || request
            .trailers
            .iter()
            .any(|h| h.name.eq_ignore_ascii_case(name))
    {
        return Err(Error::Invalid);
    }
    std::str::from_utf8(value).map_err(|_| Error::Invalid)
}
fn authenticate(body: &[u8], signature: &str, secret: &[u8]) -> Result<(), Error> {
    let hex = signature.strip_prefix("sha256=").ok_or(Error::Signature)?;
    if hex.len() != 64 {
        return Err(Error::Signature);
    }
    let mut supplied = [0u8; 32];
    for (i, pair) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let digit = |b| match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            _ => Err(Error::Signature),
        };
        supplied[i] = digit(pair[0])? * 16 + digit(pair[1])?;
    }
    let expected = hash::hmac(secret, body);
    let mut difference = 0u8;
    for i in 0..32 {
        difference |= std::hint::black_box(supplied[i] ^ expected[i]);
    }
    if difference == 0 {
        Ok(())
    } else {
        Err(Error::Signature)
    }
}
pub fn verify(request: &Request, secret: &[u8]) -> Result<Envelope, Error> {
    if secret.is_empty() || secret.len() > 4096 {
        return Err(Error::Configuration);
    }
    if request.body.len() > 1024 * 1024 {
        return Err(Error::Limit);
    }
    if request.method != "POST" {
        return Err(Error::Invalid);
    }
    authenticate(
        &request.body,
        header(request, "x-hub-signature-256")?,
        secret,
    )?;
    let event = header(request, "x-github-event")?;
    if event.is_empty()
        || event.len() > 128
        || !event.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    {
        return Err(Error::Invalid);
    }
    let Value::Object(payload) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    Ok(Envelope {
        event: event.to_owned(),
        payload,
        digest: hash::sha256(&request.body),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Header;
    fn request(body: &[u8]) -> Request {
        let sig = hash::hmac(b"test-secret", body)
            .iter()
            .map(|v| format!("{v:02x}"))
            .collect::<String>();
        Request {
            method: "POST".into(),
            target: "/v1/webhooks/github".into(),
            headers: vec![
                Header {
                    name: "X-Hub-Signature-256".into(),
                    value: format!("sha256={sig}").into_bytes(),
                },
                Header {
                    name: "X-GitHub-Event".into(),
                    value: b"issue_comment".to_vec(),
                },
            ],
            trailers: vec![],
            body: body.to_vec(),
        }
    }
    #[test]
    fn official_github_vector() {
        assert_eq!(
            authenticate(
                b"Hello, World!",
                "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17",
                b"It's a Secret to Everybody"
            ),
            Ok(())
        );
    }
    #[test]
    fn exact_bytes_and_unsigned_headers() {
        let mut req = request("{\"body\":\"héllo\"}".as_bytes());
        let digest = *verify(&req, b"test-secret").unwrap().body_digest();
        req.headers.push(Header {
            name: "X-GitHub-Delivery".into(),
            value: b"different".to_vec(),
        });
        req.headers[1].value = b"issues".to_vec();
        assert_eq!(*verify(&req, b"test-secret").unwrap().body_digest(), digest);
        req.body.push(b' ');
        assert!(matches!(
            verify(&req, b"test-secret"),
            Err(Error::Signature)
        ));
    }
    #[test]
    fn rejects_ambiguous_headers_and_legacy_signature() {
        let mut req = request(b"{}");
        req.headers.push(req.headers[0].clone());
        assert!(matches!(verify(&req, b"test-secret"), Err(Error::Invalid)));
        req.headers.pop();
        req.trailers.push(req.headers[1].clone());
        assert!(matches!(verify(&req, b"test-secret"), Err(Error::Invalid)));
        req.trailers.clear();
        req.headers[0].value = b"sha1=legacy".to_vec();
        assert!(matches!(
            verify(&req, b"test-secret"),
            Err(Error::Signature)
        ));
    }
    #[test]
    fn malformed_payloads_limits_and_configuration() {
        for body in [b"[]".as_slice(), b"null", b"{", b"\xff"] {
            assert!(matches!(
                verify(&request(body), b"test-secret"),
                Err(Error::Invalid)
            ));
        }
        let mut req = request(b"{}");
        assert!(matches!(verify(&req, b""), Err(Error::Configuration)));
        req.method = "GET".into();
        assert!(matches!(verify(&req, b"test-secret"), Err(Error::Invalid)));
        req.method = "POST".into();
        req.body.resize(1024 * 1024 + 1, 0);
        assert!(matches!(verify(&req, b"test-secret"), Err(Error::Limit)));
    }
}
