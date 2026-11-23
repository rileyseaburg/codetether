//! Explicit loopback forward proxy for HTTPS probes (RFC 9112 section 3.2.2).
//! The gateway owns upstream TLS verification; this is not a TLS implementation.
use super::{ClientResponse, LocalClient, Timed, read_response_limited};
use crate::http::Error;
use std::{
    io::{BufReader, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct ProbeProxy {
    client: LocalClient,
}
impl ProbeProxy {
    /// No ambient proxy settings, origin credentials, redirects or retries.
    /// The operator must configure this gateway to verify upstream certificates
    /// and restrict destinations to the tenant domain.
    pub fn new(address: SocketAddr, timeout: Duration, token: &str) -> Result<Self, Error> {
        if address.port() == 0 || timeout > Duration::from_secs(60) {
            return Err(Error::BadRequest);
        }
        Ok(Self {
            client: LocalClient::new(address, timeout)?.with_bearer(token)?,
        })
    }
    pub fn address(&self) -> SocketAddr {
        self.client.address
    }
    /// A single uncached GET to the fixed readiness path on HTTPS port 443.
    /// A returned 200 is transport evidence only, not tenant identity or readiness.
    pub fn readiness(&self, hostname: &str) -> Result<ClientResponse, Error> {
        if !valid_hostname(hostname) {
            return Err(Error::BadRequest);
        }
        let deadline = Instant::now()
            .checked_add(self.client.timeout)
            .ok_or(Error::BadRequest)?;
        let stream = TcpStream::connect_timeout(&self.client.address, self.client.timeout)?;
        let mut stream = Timed { stream, deadline };
        write!(
            stream,
            "GET https://{hostname}/health/ready HTTP/1.1\r\nHost: {hostname}\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nCache-Control: no-cache, no-store\r\nProxy-Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
            self.client.bearer.as_deref().ok_or(Error::BadRequest)?
        )?;
        read_response_limited(&mut BufReader::new(stream), 16_384)
    }
}
fn valid_hostname(host: &str) -> bool {
    host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && host.parse::<std::net::IpAddr>().is_err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, net::TcpListener, thread};

    fn exchange(reply: &'static [u8]) -> (Result<ClientResponse, Error>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = ProbeProxy::new(
            listener.local_addr().unwrap(),
            Duration::from_secs(2),
            "gateway-token",
        )
        .unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            stream.write_all(reply).unwrap();
            String::from_utf8(request).unwrap()
        });
        let response = proxy.readiness("tenant.example.test");
        (response, server.join().unwrap())
    }
    #[test]
    fn absolute_https_target_and_proxy_only_credential() {
        let (response, request) =
            exchange(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 2\r\n\r\n{}");
        let response = response.unwrap();
        assert_eq!(response.status, 503);
        assert_eq!(response.body, b"{}");
        assert!(request.starts_with(
            "GET https://tenant.example.test/health/ready HTTP/1.1\r\nHost: tenant.example.test\r\n"
        ));
        assert!(request.contains("\r\nProxy-Authorization: Bearer gateway-token\r\n"));
        assert!(!request.contains("\r\nAuthorization:"));
        assert!(request.contains("\r\nCache-Control: no-cache, no-store\r\n"));
    }
    #[test]
    fn redirects_and_proxy_auth_failures_are_returned_without_retry() {
        for (reply, status) in [
            (
                b"HTTP/1.1 302 Found\r\nLocation: http://other.test/\r\nContent-Length: 0\r\n\r\n"
                    .as_slice(),
                302,
            ),
            (
                b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n"
                    .as_slice(),
                407,
            ),
        ] {
            assert_eq!(exchange(reply).0.unwrap().status, status);
        }
    }
    #[test]
    fn rejects_oversized_responses() {
        assert!(matches!(
            exchange(b"HTTP/1.1 200 OK\r\nContent-Length: 16385\r\n\r\n").0,
            Err(Error::PayloadTooLarge)
        ));
    }
    #[test]
    fn rejects_ambiguous_targets_before_connecting() {
        let proxy = ProbeProxy::new(
            "127.0.0.1:1".parse().unwrap(),
            Duration::from_secs(1),
            "token",
        )
        .unwrap();
        for host in [
            "",
            "localhost",
            "127.0.0.1",
            "::1",
            "https://tenant.test",
            "tenant.test:443",
            "user@tenant.test",
            "tenant.test/path",
            "tenant.test?query",
            "tenant.test#fragment",
            "tenant.test\r\nX: y",
            ".tenant.test",
            "tenant..test",
            "tenant.test.",
            "-tenant.test",
            "tenant-.test",
            "TENANT.test",
        ] {
            assert!(
                matches!(proxy.readiness(host), Err(Error::BadRequest)),
                "{host:?}"
            );
        }
        assert!(!valid_hostname(&format!("{}.test", "a".repeat(64))));
        assert!(valid_hostname("tenant-123.example.test"));
    }
    #[test]
    fn requires_bounded_loopback_gateway_and_safe_credential() {
        for (address, timeout, token) in [
            ("192.0.2.1:80", 1, "token"),
            ("127.0.0.1:0", 1, "token"),
            ("127.0.0.1:80", 0, "token"),
            ("127.0.0.1:80", 61, "token"),
            ("127.0.0.1:80", 1, ""),
            ("127.0.0.1:80", 1, "token\r\nX: y"),
        ] {
            assert!(
                ProbeProxy::new(
                    address.parse().unwrap(),
                    Duration::from_secs(timeout),
                    token
                )
                .is_err()
            );
        }
    }
}
