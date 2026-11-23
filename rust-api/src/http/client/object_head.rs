//! Read object metadata over a fixed authenticated loopback HTTPS gateway.
use super::{LocalClient, Timed, read_response_headers};
use crate::{http::Error, object_storage::SignedUrl};
use std::{
    io::{BufReader, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};
/// No Debug: this object contains the gateway credential.
pub struct Gateway {
    client: LocalClient,
    host: String,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Metadata {
    pub status: u16,
    pub content_length: Option<u64>,
    pub etag: Option<String>,
    pub version_id: Option<String>,
    pub checksum_sha256: Option<String>,
}
impl Gateway {
    /// The operator must restrict proxy forwarding to this storage origin and
    /// require verified upstream TLS. No ambient proxy configuration is used.
    pub fn new(address: SocketAddr, origin: &str, token: &str) -> Result<Self, Error> {
        let host = origin
            .strip_prefix("https://")
            .filter(|h| crate::object_storage::authority(h))
            .ok_or(Error::BadRequest)?;
        if address.port() == 0 {
            return Err(Error::BadRequest);
        }
        Ok(Self {
            client: LocalClient::new(address, Duration::from_secs(10))?.with_bearer(token)?,
            host: host.strip_suffix(":443").unwrap_or(host).into(),
        })
    }
    /// The URL must have been signed for HEAD. Returns response metadata only;
    /// callers must require status 200 and validate size/checksum/version policy.
    pub fn head(&self, url: &SignedUrl) -> Result<Metadata, Error> {
        if !url.as_str().starts_with(&format!("https://{}/", self.host))
            || url.as_str().len() > 32768
        {
            return Err(Error::BadRequest);
        }
        let deadline = Instant::now()
            .checked_add(self.client.timeout)
            .ok_or(Error::BadRequest)?;
        let stream = TcpStream::connect_timeout(&self.client.address, self.client.timeout)?;
        let mut stream = Timed { stream, deadline };
        write!(
            stream,
            "HEAD {} HTTP/1.1\r\nHost: {}\r\nAccept-Encoding: identity\r\nCache-Control: no-cache, no-store\r\nProxy-Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
            url.as_str(),
            self.host,
            self.client.bearer.as_deref().ok_or(Error::BadRequest)?
        )?;
        read(&mut BufReader::new(stream))
    }
}
fn read<R: std::io::BufRead>(reader: &mut R) -> Result<Metadata, Error> {
    let (_, status, headers) = read_response_headers(reader)?;
    let value = |name: &str| -> Result<Option<String>, Error> {
        let mut matches = headers.iter().filter(|h| h.name == name);
        let first = matches.next();
        if matches.next().is_some() {
            return Err(Error::BadRequest);
        }
        first
            .map(|h| {
                std::str::from_utf8(&h.value)
                    .map(str::to_owned)
                    .map_err(|_| Error::BadRequest)
            })
            .transpose()
    };
    let length = value("content-length")?;
    if length.is_some() && value("transfer-encoding")?.is_some() {
        return Err(Error::BadRequest);
    }
    let content_length = length
        .map(|v| {
            if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::BadRequest);
            }
            v.parse::<u64>().map_err(|_| Error::BadRequest)
        })
        .transpose()?;
    if status == 200 && content_length.is_none() {
        return Err(Error::BadRequest);
    }
    let etag = value("etag")?;
    if etag
        .as_ref()
        .is_some_and(|v| v.is_empty() || v.len() > 1024)
    {
        return Err(Error::BadRequest);
    }
    let version_id = value("x-amz-version-id")?;
    let checksum_sha256 = value("x-amz-checksum-sha256")?;
    if version_id
        .as_ref()
        .is_some_and(|v| v.is_empty() || v.len() > 1024)
        || checksum_sha256
            .as_ref()
            .is_some_and(|v| v.is_empty() || v.len() > 256)
    {
        return Err(Error::BadRequest);
    }
    // RFC 9110 HEAD responses have no content, even with a Content-Length for
    // the selected representation. Do not read or allocate that many bytes.
    Ok(Metadata {
        status,
        content_length,
        etag,
        version_id,
        checksum_sha256,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::object_storage::{Method, Signer};
    use std::{
        io::{BufRead, Cursor, Read},
        net::TcpListener,
    };
    #[test]
    fn head_preserves_large_lengths_without_reading_content() {
        let response=b"HTTP/1.1 200 OK\r\nContent-Length: 9000000000\r\nETag: \"etag\"\r\nx-amz-version-id: version\r\nx-amz-checksum-sha256: checksum\r\n\r\nnot-consumed";
        let mut cursor = Cursor::new(response);
        let result = read(&mut cursor).unwrap();
        assert_eq!(result.content_length, Some(9_000_000_000));
        assert_eq!(result.etag.as_deref(), Some("\"etag\""));
        assert_eq!(result.version_id.as_deref(), Some("version"));
        let mut remaining = String::new();
        cursor.read_to_string(&mut remaining).unwrap();
        assert_eq!(remaining, "not-consumed");
    }
    #[test]
    fn ambiguous_or_incomplete_metadata_is_rejected() {
        for headers in [
            "",
            "Content-Length: -1\r\n",
            "Content-Length: 18446744073709551616\r\n",
            "Content-Length: 1\r\nContent-Length: 1\r\n",
            "Content-Length: 1\r\nTransfer-Encoding: chunked\r\n",
            "Content-Length: 1\r\nETag: a\r\nETag: b\r\n",
        ] {
            assert!(
                read(&mut Cursor::new(format!(
                    "HTTP/1.1 200 OK\r\n{headers}\r\n"
                )))
                .is_err()
            );
        }
        assert_eq!(
            read(&mut Cursor::new(b"HTTP/1.1 404 Not Found\r\n\r\n"))
                .unwrap()
                .status,
            404
        );
    }
    #[test]
    fn gateway_binds_origin_and_sends_a_single_head() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let gateway = Gateway::new(
            listener.local_addr().unwrap(),
            "https://storage.test:443",
            "gateway-fixture",
        )
        .unwrap();
        let sign = |origin| {
            Signer::new(origin, "region", "access", "secret", None)
                .unwrap()
                .presign(
                    Method::Head,
                    Some("bucket"),
                    "object",
                    "20261123T000000Z",
                    30,
                )
                .unwrap()
        };
        assert!(gateway.head(&sign("https://other.test")).is_err());
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
        listener.set_nonblocking(false).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            assert!(request.starts_with("HEAD https://storage.test/bucket/object?"));
            assert!(request.contains("\r\nHost: storage.test\r\n"));
            assert!(request.contains("\r\nProxy-Authorization: Bearer gateway-fixture\r\n"));
            assert!(!request.contains("\r\nAuthorization:"));
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 500000000\r\nETag: \"test\"\r\n\r\n",
                )
                .unwrap();
        });
        let result = gateway.head(&sign("https://storage.test")).unwrap();
        assert_eq!(result.content_length, Some(500_000_000));
        server.join().unwrap();
    }
}
