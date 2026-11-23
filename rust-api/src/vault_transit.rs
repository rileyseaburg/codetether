//! Vault Transit RSA signing transport; private keys remain in Vault.
//! Compose with github::session, which verifies the returned signature locally.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    vault::Error,
};
pub struct Signer {
    client: LocalClient,
    token: String,
    mount: String,
    key: String,
    version: u64,
}
fn segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
impl Signer {
    pub fn new(
        client: LocalClient,
        token: String,
        mount: String,
        key: String,
        version: u64,
    ) -> Result<Self, Error> {
        if !segment(&mount)
            || !segment(&key)
            || version == 0
            || version > i32::MAX as u64
            || token.is_empty()
            || token.len() > 4096
            || !token.bytes().all(|b| (33..=126).contains(&b))
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            client,
            token,
            mount,
            key,
            version,
        })
    }
    /// RSASSA-PKCS1-v1_5 with SHA-256 over the exact input, not a caller hash.
    /// Version pinning prevents a key rotation from silently changing the signer.
    pub fn sign(
        &self,
        input: &[u8],
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Vec<u8>, Error> {
        if input.is_empty() || input.len() > 8192 {
            return Err(Error::Invalid);
        }
        let payload = json::encode(&Value::Object(Object::from([
            ("input".into(), Value::String(crate::base64::encode(input))),
            ("key_version".into(), Value::from(self.version)),
            ("hash_algorithm".into(), Value::String("sha2-256".into())),
            (
                "signature_algorithm".into(),
                Value::String("pkcs1v15".into()),
            ),
            ("prehashed".into(), Value::Bool(false)),
        ])));
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = self
            .client
            .vault_json(
                "POST",
                &format!("/v1/{}/sign/{}", self.mount, self.key),
                payload.as_bytes(),
                &self.token,
            )
            .map_err(|_| Error::Unknown)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        if response.status != 200 {
            return Err(if (400..500).contains(&response.status) {
                Error::Rejected(response.status)
            } else {
                Error::Unknown
            });
        }
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unknown)?)
                .map_err(|_| Error::Unknown)?
        else {
            return Err(Error::Unknown);
        };
        let Some(Value::Object(data)) = body.get("data") else {
            return Err(Error::Unknown);
        };
        let Some(Value::String(signature)) = data.get("signature") else {
            return Err(Error::Unknown);
        };
        let raw = signature
            .strip_prefix(&format!("vault:v{}:", self.version))
            .ok_or(Error::Unknown)?;
        let bytes = crate::base64::decode(raw, 1024).ok_or(Error::Unknown)?;
        if !matches!(bytes.len(), 256 | 384 | 512 | 1024) {
            return Err(Error::Unknown);
        }
        Ok(bytes)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        time::Duration,
    };
    #[test]
    fn pinned_rs256_wire_and_response_validation() {
        for (version, revoke, success) in [(3, false, true), (2, false, false), (3, true, false)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let signer = Signer::new(
                LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap(),
                "fixture-token".into(),
                "transit".into(),
                "github-app".into(),
                3,
            )
            .unwrap();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let request = crate::http::read_request(&mut BufReader::new(&mut socket)).unwrap();
                assert_eq!(request.target, "/v1/transit/sign/github-app");
                assert_eq!(request.method, "POST");
                let Value::Object(body) =
                    json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                else {
                    panic!()
                };
                assert_eq!(body["input"], Value::String("aGVsbG8=".into()));
                assert_eq!(body["key_version"], Value::from(3u64));
                assert_eq!(
                    body["signature_algorithm"],
                    Value::String("pkcs1v15".into())
                );
                assert_eq!(body["prehashed"], Value::Bool(false));
                let response = format!(
                    r#"{{"data":{{"signature":"vault:v{version}:{}"}}}}"#,
                    crate::base64::encode(&[7u8; 256])
                );
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            });
            let mut checks = 0;
            let result = signer.sign(b"hello", || {
                checks += 1;
                !revoke || checks == 1
            });
            assert_eq!(result.is_ok(), success);
            if revoke {
                assert_eq!(result, Err(Error::Forbidden));
            }
            server.join().unwrap();
            assert_eq!(signer.sign(b"hello", || false), Err(Error::Forbidden));
        }
    }
}
