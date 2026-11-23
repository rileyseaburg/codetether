//! GitHub App JWT exchange. The caller supplies a signed short-lived app JWT;
//! signing and trusted installation binding are separate from this transport.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
use std::{net::SocketAddr, time::Duration};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Expired,
}
/// Deliberately not Debug/serializable. Credentials never enter task metadata.
pub struct Token {
    bearer: String,
    expires: Timestamp,
}
impl Token {
    /// Public expiry metadata only; the bearer remains private.
    pub fn expires_at(&self) -> &Timestamp {
        &self.expires
    }
    pub fn bearer(&self, now: &Timestamp) -> Result<&str, Error> {
        if self.expires.elapsed_utc_micros(now) <= 30_000_000 {
            Err(Error::Expired)
        } else {
            Ok(&self.bearer)
        }
    }
    fn parse(bytes: &[u8], now: &Timestamp) -> Result<Self, Error> {
        let Value::Object(row) =
            json::parse(std::str::from_utf8(bytes).map_err(|_| Error::Unavailable)?)
                .map_err(|_| Error::Unavailable)?
        else {
            return Err(Error::Unavailable);
        };
        let Some(Value::String(bearer)) = row.get("token") else {
            return Err(Error::Unavailable);
        };
        // Validate header safety without assuming the old fixed 40-character format.
        LocalClient::new(
            "127.0.0.1:1".parse().map_err(|_| Error::Invalid)?,
            Duration::from_secs(1),
        )
        .map_err(|_| Error::Invalid)?
        .with_bearer(bearer)
        .map_err(|_| Error::Unavailable)?;
        let Some(Value::String(expiry)) = row.get("expires_at") else {
            return Err(Error::Unavailable);
        };
        if !expiry.ends_with('Z') {
            return Err(Error::Unavailable);
        };
        let expires = Timestamp::from_value(&Value::String(expiry.clone()))
            .map_err(|_| Error::Unavailable)?;
        let remaining = expires.elapsed_utc_micros(now);
        if remaining <= 30_000_000 || remaining > 3_660_000_000 {
            return Err(Error::Expired);
        };
        Ok(Self {
            bearer: bearer.clone(),
            expires,
        })
    }
}
/// Restricts the minted token to one configured repository. The TLS-verifying
/// gateway must pin its upstream to GitHub. `clock` is sampled after exchange.
pub fn exchange(
    address: SocketAddr,
    app_jwt: &str,
    installation: u64,
    repository: &str,
    mut authorize: impl FnMut() -> Result<(), Error>,
    mut clock: impl FnMut() -> Result<Timestamp, Error>,
) -> Result<Token, Error> {
    if installation == 0 || installation > i64::MAX as u64 {
        return Err(Error::Invalid);
    };
    super::checkout::repository(repository).map_err(|_| Error::Invalid)?;
    let name = repository.split_once('/').ok_or(Error::Invalid)?.1;
    let http = LocalClient::new(address, Duration::from_secs(30))
        .map_err(|_| Error::Invalid)?
        .with_bearer(app_jwt)
        .map_err(|_| Error::Invalid)?;
    let body = json::encode(&Value::Object(Object::from([(
        "repositories".into(),
        Value::Array(vec![Value::String(name.into())]),
    )])));
    authorize()?;
    let response = http
        .post_github_json(
            &format!("/app/installations/{installation}/access_tokens"),
            body.as_bytes(),
        )
        .map_err(|_| Error::Unavailable)?;
    if response.status != 201 {
        return Err(Error::Unavailable);
    };
    authorize()?;
    Token::parse(&response.body, &clock()?)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn now() -> Timestamp {
        Timestamp::from_value(&Value::String("2026-11-23T00:00:00Z".into())).unwrap()
    }
    #[test]
    fn token_formats_expiry_and_header_safety() {
        let modern = format!(
            "ghs_123_{}.{}.{}",
            "a".repeat(200),
            "b".repeat(200),
            "c".repeat(200)
        );
        let body = format!(r#"{{"token":"{modern}","expires_at":"2026-11-23T01:00:00Z"}}"#);
        let token = Token::parse(body.as_bytes(), &now()).unwrap();
        assert_eq!(token.bearer(&now()).unwrap(), modern);
        assert_eq!(
            crate::timestamp::ProtoTimestamp::from_stored(token.expires_at())
                .unwrap()
                .as_str(),
            "2026-11-23T01:00:00Z"
        );
        assert_eq!(
            token.bearer(
                &Timestamp::from_value(&Value::String("2026-11-23T00:59:31Z".into())).unwrap()
            ),
            Err(Error::Expired)
        );
        for expiry in [
            "2026-11-22T23:59:00Z",
            "2026-11-23T00:00:30Z",
            "2026-11-24T00:00:00Z",
            "2026-11-23T01:00:00",
        ] {
            assert!(
                Token::parse(
                    body.replace("2026-11-23T01:00:00Z", expiry).as_bytes(),
                    &now()
                )
                .is_err()
            );
        }
        assert!(
            Token::parse(
                br#"{"token":"bad\r\nheader","expires_at":"2026-11-23T01:00:00Z"}"#,
                &now()
            )
            .is_err()
        );
    }
    #[test]
    fn exchange_scopes_request_and_rechecks_identity() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
            thread,
        };
        for revoke in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, "POST /app/installations/7/access_tokens HTTP/1.1\r\n");
                let mut length = 0;
                let mut headers = String::new();
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.strip_prefix("Content-Length: ") {
                        length = n.trim().parse::<usize>().unwrap();
                    }
                    headers.push_str(&line);
                }
                assert!(headers.contains("Authorization: Bearer synthetic.app.jwt\r\n"));
                assert!(headers.contains("X-GitHub-Api-Version: 2026-03-10\r\n"));
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(body, br#"{"repositories":["repo"]}"#);
                let response = r#"{"token":"ghs_example","expires_at":"2026-11-23T01:00:00Z"}"#;
                write!(
                    stream,
                    "HTTP/1.1 201 Created\r\nContent-Length: {}\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            });
            let mut checks = 0;
            let result = exchange(
                address,
                "synthetic.app.jwt",
                7,
                "owner/repo",
                || {
                    checks += 1;
                    if revoke && checks == 2 {
                        Err(Error::Forbidden)
                    } else {
                        Ok(())
                    }
                },
                || Ok(now()),
            );
            assert_eq!(checks, 2);
            if revoke {
                assert!(matches!(result, Err(Error::Forbidden)));
            } else {
                assert_eq!(result.unwrap().bearer(&now()).unwrap(), "ghs_example");
            }
            server.join().unwrap();
        }
    }
}
