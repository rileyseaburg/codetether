//! Repository-scoped installation token refresh, independent of the signing
//! backend. Signatures are verified locally before an App JWT leaves the process.
use super::{
    app_jwt,
    installation_token::{self, Error, Token},
};
use crate::{identity::jwt::RsaPublicKey, timestamp::Timestamp};
use std::{net::SocketAddr, time::Duration};
pub struct Config<'a> {
    pub address: SocketAddr,
    pub client_id: &'a str,
    pub key: &'a RsaPublicKey,
    pub installation: u64,
    pub repository: &'a str,
}
/// One immutable app/key/gateway/repository binding. Recreate on configuration
/// rotation; credentials are intentionally not Debug, Clone, or serializable.
pub struct Session<'a> {
    config: Config<'a>,
    cached: Option<Token>,
}
impl<'a> Session<'a> {
    pub fn repository(&self) -> &str {
        self.config.repository
    }
    pub fn installation(&self) -> u64 {
        self.config.installation
    }
    pub fn address(&self) -> SocketAddr {
        self.config.address
    }
    pub fn new(config: Config<'a>) -> Result<Self, Error> {
        super::checkout::repository(config.repository).map_err(|_| Error::Invalid)?;
        if config.installation == 0
            || config.installation > i64::MAX as u64
            || config.client_id.is_empty()
            || config.client_id.len() > 255
            || !config
                .client_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(Error::Invalid);
        }
        crate::http::client::LocalClient::new(config.address, Duration::from_secs(30))
            .map_err(|_| Error::Invalid)?;
        Ok(Self {
            config,
            cached: None,
        })
    }
    /// Reauthorize even cached credentials. Refresh within the token's 30-second
    /// expiry margin; failed refresh never falls back to a stale credential.
    pub fn token(
        &mut self,
        mut sign: impl FnMut(&[u8]) -> Result<Vec<u8>, Error>,
        mut authorize: impl FnMut() -> Result<(), Error>,
        mut clock: impl FnMut() -> Result<Timestamp, Error>,
    ) -> Result<&Token, Error> {
        authorize()?;
        let now = clock()?;
        if self.cached.as_ref().is_some_and(|t| t.bearer(&now).is_ok()) {
            authorize()?;
            let token = self.cached.as_ref().ok_or(Error::Unavailable)?;
            token.bearer(&clock()?)?;
            return Ok(token);
        }
        self.cached = None;
        let pending =
            app_jwt::Pending::new(self.config.client_id, &now).map_err(|_| Error::Invalid)?;
        let signature = sign(pending.signing_input())?;
        authorize()?;
        let credential = pending
            .finish(&signature, self.config.key, &clock()?)
            .map_err(|e| match e {
                app_jwt::Error::Expired => Error::Expired,
                _ => Error::Invalid,
            })?;
        let token = installation_token::exchange(
            self.config.address,
            credential.bearer(&clock()?).map_err(|_| Error::Expired)?,
            self.config.installation,
            self.config.repository,
            &mut authorize,
            &mut clock,
        )?;
        authorize()?;
        token.bearer(&clock()?)?;
        self.cached = Some(token);
        self.cached.as_ref().ok_or(Error::Unavailable)
    }
    pub fn invalidate(&mut self) {
        self.cached = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        identity::jwt::UnverifiedToken,
        json::{self, Value},
    };
    use std::{
        cell::Cell,
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
    };
    fn fixture() -> (RsaPublicKey, Vec<String>) {
        let Value::Object(f) =
            json::parse(include_str!("../../tests/fixtures/github-app-session.json")).unwrap()
        else {
            panic!()
        };
        let Value::Array(rows) = &f["samples"] else {
            panic!()
        };
        let tokens = rows
            .iter()
            .map(|r| {
                let Value::Object(r) = r else { panic!() };
                let Value::String(t) = &r["token"] else {
                    panic!()
                };
                t.clone()
            })
            .collect::<Vec<_>>();
        let key = UnverifiedToken::parse_svid(&tokens[0])
            .unwrap()
            .select_key(&json::encode(&f["jwks"]))
            .unwrap();
        (key, tokens)
    }
    fn now(t: u64) -> Timestamp {
        Timestamp::from_epoch_seconds(t as f64).unwrap()
    }
    #[test]
    fn refreshes_scoped_tokens_and_rechecks_cached_access() {
        let (key, tokens) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let monitor = listener.try_clone().unwrap();
        let expected = tokens.clone();
        let server = thread::spawn(move || {
            for (index, jwt) in expected.iter().enumerate() {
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
                        length = n.trim().parse().unwrap();
                    }
                    headers.push_str(&line);
                }
                assert!(headers.contains(&format!("Authorization: Bearer {jwt}\r\n")));
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(body, br#"{"repositories":["repo"]}"#);
                let expiry = if index == 0 {
                    "1970-01-01T01:16:40Z"
                } else {
                    "1970-01-01T02:16:10Z"
                };
                let body =
                    format!(r#"{{"token":"synthetic-token-{index}","expires_at":"{expiry}"}}"#);
                write!(
                    stream,
                    "HTTP/1.1 201 Created\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let mut session = Session::new(Config {
            address,
            client_id: "Iv1.example",
            key: &key,
            installation: 7,
            repository: "owner/repo",
        })
        .unwrap();
        let time = Cell::new(1000);
        let signatures = Cell::new(0);
        let sign = |input: &[u8]| {
            let parsed = UnverifiedToken::parse_svid(&tokens[signatures.get()]).unwrap();
            assert_eq!(input, parsed.signing_input());
            signatures.set(signatures.get() + 1);
            Ok(parsed.signature().to_vec())
        };
        assert_eq!(
            session
                .token(sign, || Ok(()), || Ok(now(time.get())))
                .unwrap()
                .bearer(&now(1000))
                .unwrap(),
            "synthetic-token-0"
        );
        assert_eq!(
            session
                .token(
                    |_| panic!("cached token must not sign"),
                    || Ok(()),
                    || Ok(now(1001))
                )
                .unwrap()
                .bearer(&now(1001))
                .unwrap(),
            "synthetic-token-0"
        );
        assert!(matches!(
            session.token(|_| panic!(), || Err(Error::Forbidden), || Ok(now(1001))),
            Err(Error::Forbidden)
        ));
        time.set(4570);
        assert_eq!(
            session
                .token(sign, || Ok(()), || Ok(now(time.get())))
                .unwrap()
                .bearer(&now(4570))
                .unwrap(),
            "synthetic-token-1"
        );
        assert_eq!(signatures.get(), 2);
        server.join().unwrap();
        // An expired cached token is cleared even when its refresh fails.
        assert!(matches!(
            session.token(|_| Err(Error::Unavailable), || Ok(()), || Ok(now(8140))),
            Err(Error::Unavailable)
        ));
        assert!(session.cached.is_none());
        monitor.set_nonblocking(true).unwrap();
        assert!(matches!(monitor.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    }
    #[test]
    fn invalid_signatures_and_post_sign_revocation_never_exchange() {
        let (key, tokens) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut session = Session::new(Config {
            address: listener.local_addr().unwrap(),
            client_id: "Iv1.example",
            key: &key,
            installation: 7,
            repository: "owner/repo",
        })
        .unwrap();
        assert!(matches!(
            session.token(|_| Ok(vec![0; 256]), || Ok(()), || Ok(now(1000))),
            Err(Error::Invalid)
        ));
        let mut checks = 0;
        assert!(matches!(
            session.token(
                |_| Ok(UnverifiedToken::parse_svid(&tokens[0])
                    .unwrap()
                    .signature()
                    .to_vec()),
                || {
                    checks += 1;
                    if checks == 2 {
                        Err(Error::Forbidden)
                    } else {
                        Ok(())
                    }
                },
                || Ok(now(1000))
            ),
            Err(Error::Forbidden)
        ));
        assert!(session.cached.is_none());
        session.invalidate();
        assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    }
}
