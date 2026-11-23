//! Bounded, direct loopback HTTP requests for local service integrations.
pub mod proxy;
pub mod event_stream;
pub mod object_head;
use super::{Error, MAX_BODY, MAX_HEADERS, chunked, fields};
use std::{
    io::{self, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct LocalClient {
    address: SocketAddr,
    host: String,
    timeout: Duration,
    bearer: Option<String>,
    scheme: &'static str,
    response_limit: usize,
    accept: &'static str,
}
pub struct ClientResponse {
    pub status: u16,
    pub body: Vec<u8>,
}
impl LocalClient {
    pub fn new(address: SocketAddr, timeout: Duration) -> Result<Self, Error> {
        if !address.ip().is_loopback() || timeout.is_zero() {
            return Err(Error::BadRequest);
        }
        Ok(Self {
            address,
            host: address.to_string(),
            timeout,
            bearer: None,
            scheme: "Bearer",
            response_limit: MAX_BODY,
            accept: "application/json",
        })
    }
    /// Explicit operator-configured HTTP destination. Only the Job supervisor
    /// uses DNS/remote HTTP; ordinary service integrations stay loopback-only.
    pub(crate) fn configured_http(address: SocketAddr, host: &str, timeout: Duration) -> Result<Self, Error> {
        if address.port() == 0 || timeout.is_zero() || host.is_empty() || host.len() > 320
            || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".:-[]".contains(&b)) {
            return Err(Error::BadRequest);
        }
        let mut client = Self::new("127.0.0.1:1".parse().map_err(|_|Error::BadRequest)?, timeout)?;
        client.address = address;
        client.host = host.into();
        Ok(client)
    }
    /// Explicit service credential, never ambient environment or request headers.
    pub fn with_bearer(mut self, token: &str) -> Result<Self, Error> {
        let base = token.trim_end_matches('=');
        if token.len() > 4096
            || base.is_empty()
            || !base
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
        {
            return Err(Error::BadRequest);
        }
        self.scheme = "Bearer";
        self.bearer = Some(token.into());
        Ok(self)
    }
    pub fn address(&self) -> SocketAddr { self.address }
    /// Forgejo token authentication, subject to the same header validation.
    pub fn with_token(self, token: &str) -> Result<Self, Error> {
        let mut client = self.with_bearer(token)?;
        client.scheme = "token";
        Ok(client)
    }
    /// No proxy, DNS, redirects, TLS downgrade, or automatic retries.
    pub fn post_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        self.request("POST", path, body, &[])
    }
    /// Current MCP stateless request metadata mirrored in transport headers.
    pub(crate) fn post_mcp_json(&self, method: &str, name: Option<&str>, body: &[u8]) -> Result<ClientResponse, Error> {
        if !matches!(method, "server/discover" | "tools/list" | "tools/call") || (method == "tools/call") != name.is_some() {
            return Err(Error::BadRequest);
        }
        let mut headers=vec![("Mcp-Protocol-Version",crate::mcp::VERSION.into()),("Mcp-Method",method.into())];
        if let Some(name)=name {
            if name.is_empty() || name.len()>512 || name.chars().any(char::is_control) { return Err(Error::BadRequest); }
            headers.push(("Mcp-Name",format!("=?base64?{}?=",crate::base64::encode(name.as_bytes()))));
        }
        let mut client = self.clone();
        client.accept = "application/json, text/event-stream";
        client.request("POST", "/mcp", body, &headers)
    }
    /// Read the final status only; probe bodies are neither buffered nor followed.
    pub(crate) fn health_status(&self, method: &str, path: &str) -> Result<u16, Error> {
        if !matches!(method, "GET" | "POST" | "HEAD") || !path.starts_with('/') || path.starts_with("//")
            || path.len() > 8192 || path.bytes().any(|b| b <= 32 || b >= 127 || b == b'#') { return Err(Error::BadRequest); }
        let deadline = Instant::now().checked_add(self.timeout).ok_or(Error::BadRequest)?;
        let socket = TcpStream::connect_timeout(&self.address, self.timeout)?;
        let mut stream = Timed { stream: socket, deadline };
        write!(stream, "{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept: */*\r\nConnection: close\r\nContent-Length: 0\r\n", self.host)?;
        if let Some(token) = &self.bearer { write!(stream, "Authorization: Bearer {token}\r\n")?; }
        stream.write_all(b"\r\n")?;
        Ok(read_response_headers(&mut BufReader::new(stream))?.1)
    }
    /// Structured CloudEvents JSON; context attributes remain in the body.
    /// No redirects or retries: callers must retain uncertain delivery state.
    pub fn post_cloudevent(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        self.request_typed("POST", path, body, &[], "application/cloudevents+json")
    }
    /// Explicit JSON replacement/update; no automatic retry.
    /// Caller supplies and retains the operation key; never retries a PUT.
    pub fn put_idempotent_json(&self,path:&str,body:&[u8],key:&str)->Result<ClientResponse,Error>{
        if key.is_empty()||key.len()>128||!key.bytes().all(|b|b.is_ascii_alphanumeric()||b"-_.".contains(&b)){return Err(Error::BadRequest);}
        self.request_typed("PUT",path,body,&[("Idempotency-Key",key.into())],"application/json")
    }
    pub fn put_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        self.request("PUT", path, body, &[])
    }
    /// Vault KV calls use a dedicated credential header, separate from gateway auth.
    pub(crate) fn vault_json(&self, method: &str, path: &str, body: &[u8], token: &str) -> Result<ClientResponse, Error> {
        if !matches!(method, "GET" | "POST") || token.is_empty() || token.len()>4096 || !token.bytes().all(|b| (33..=126).contains(&b)) {
            return Err(Error::BadRequest);
        }
        self.request(method, path, body, &[("X-Vault-Token", token.into())])
    }
    /// Explicit OAuth form exchange. No redirects, retries or ambient credentials.
    pub(crate) fn post_oauth_form(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        self.request_typed("POST", path, body, &[], "application/x-www-form-urlencoded")
    }
    /// Form-encoded API request with a caller-owned stable operation key.
    /// The caller must retain the key and exact body across uncertain outcomes.
    pub fn post_idempotent_form(&self, path: &str, body: &[u8], key: &str) -> Result<ClientResponse, Error> {
        if key.is_empty() || key.len() > 255 || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
            return Err(Error::BadRequest);
        }
        self.request_typed("POST", path, body, &[("Idempotency-Key", key.into())], "application/x-www-form-urlencoded")
    }
    /// Version-pinned Stripe form request; no retries or redirect following.
    pub fn post_versioned_form(&self, path: &str, body: &[u8], key: &str, version: &str) -> Result<ClientResponse, Error> {
        if key.is_empty() || key.len()>255 || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || version.is_empty() || version.len()>100 || !version.bytes().all(|b|b.is_ascii_alphanumeric() || b"-.".contains(&b)) {
            return Err(Error::BadRequest);
        }
        self.request_typed("POST",path,body,&[("Idempotency-Key",key.into()),("Stripe-Version",version.into())],"application/x-www-form-urlencoded")
    }
    /// Read-only provider credential probe through an operator-bound gateway.
    pub(crate) fn get_provider_models(&self, path: &str, key: &str, auth: &str, version: Option<&str>) -> Result<ClientResponse, Error> {
        if key.is_empty() || key.len()>8192 || !key.bytes().all(|b| (33..=126).contains(&b)) { return Err(Error::BadRequest); }
        let mut headers = match auth {
            "bearer" => vec![("Authorization", format!("Bearer {key}"))],
            "x-api-key" => vec![("X-API-Key", key.to_owned())],
            "api-key" => vec![("Api-Key", key.to_owned())],
            "x-goog-api-key" => vec![("X-Goog-Api-Key", key.to_owned())],
            _ => return Err(Error::BadRequest),
        };
        if let Some(v) = version {
            if v.is_empty() || v.len()>64 || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) { return Err(Error::BadRequest); }
            headers.push(("Anthropic-Version", v.into()));
        }
        self.request("GET", path, &[], &headers)
    }
    /// Explicit internal-service API key, in addition to any gateway bearer.
    pub fn post_api_key_json(&self, path: &str, body: &[u8], api_key: &str) -> Result<ClientResponse, Error> {
        if api_key.is_empty() || api_key.len()>4096 || !api_key.bytes().all(|b| (33..=126).contains(&b)) {
            return Err(Error::BadRequest);
        }
        self.request("POST", path, body, &[("X-API-Key",api_key.into())])
    }
    /// Apply a JSON update without retries or redirect following.
    pub fn patch_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        self.request("PATCH", path, body, &[])
    }
    /// Bounded raw downloads for diff evidence; other calls retain the 1 MiB limit.
    pub fn get_bytes(&self, path: &str, limit: usize) -> Result<ClientResponse, Error> {
        if limit == 0 || limit > 20_000_000 { return Err(Error::BadRequest); }
        let mut download = self.clone();
        download.response_limit = limit;
        download.accept = "*/*";
        download.request("GET", path, &[], &[])
    }
    /// Read a JSON resource using the same bounded transport and no redirects.
    pub fn get_json(&self, path: &str) -> Result<ClientResponse, Error> {
        self.request("GET", path, &[], &[])
    }
    /// Version-pinned GitHub read through an operator-configured loopback gateway.
    pub(crate) fn get_github_json(&self, path: &str) -> Result<ClientResponse, Error> {
        let mut client = self.clone();
        client.accept = "application/vnd.github+json";
        client.request("GET", path, &[], &[
            ("X-GitHub-Api-Version", "2026-03-10".into()),
            ("User-Agent", "CodeTether".into()),
        ])
    }
    /// GitHub installation-token exchange; no redirect following or retries.
    pub(crate) fn post_github_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        let mut client=self.clone();
        client.accept="application/vnd.github+json";
        client.request("POST",path,body,&[("X-GitHub-Api-Version","2026-03-10".into()),("User-Agent","CodeTether".into())])
    }
    /// Version-pinned GitHub merge; a single attempt without redirects.
    pub(crate) fn put_github_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        let mut client=self.clone();
        client.accept="application/vnd.github+json";
        client.request("PUT",path,body,&[("X-GitHub-Api-Version","2026-03-10".into()),("User-Agent","CodeTether".into())])
    }
    /// Version-pinned GitHub update without redirects or retries.
    pub(crate) fn patch_github_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        let mut client=self.clone();
        client.accept="application/vnd.github+json";
        client.request("PATCH",path,body,&[("X-GitHub-Api-Version","2026-03-10".into()),("User-Agent","CodeTether".into())])
    }
    /// Sign the exact outgoing body; header names and values cannot be supplied
    /// by untrusted request metadata. Uses the existing CodeTether webhook format.
    pub fn post_signed_json(
        &self,
        path: &str,
        body: &[u8],
        secret: &[u8],
        timestamp: u64,
    ) -> Result<ClientResponse, Error> {
        if secret.is_empty() || secret.len() > 4096 || body.len() > MAX_BODY {
            return Err(Error::BadRequest);
        }
        let digest = crate::hash::hmac(secret, body);
        let signature = format!(
            "sha256={}",
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        self.request(
            "POST",
            path,
            body,
            &[
                ("X-CodeTether-Signature", signature),
                ("X-CodeTether-Timestamp", timestamp.to_string()),
            ],
        )
    }
    /// Kubernetes and other RFC 7396 merge-patch endpoints.
    pub fn merge_patch_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        self.request_typed("PATCH", path, body, &[], "application/merge-patch+json")
    }
    /// Kubernetes built-in resources: merge keyed container lists by name.
    pub fn strategic_patch_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        self.request_typed("PATCH", path, body, &[], "application/strategic-merge-patch+json")
    }
    /// Legacy upstream APIs that explicitly require a JSON GET body.
    pub(crate) fn get_body_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        self.request("GET", path, body, &[])
    }
    pub fn delete_json(&self, path: &str, body: &[u8]) -> Result<ClientResponse, Error> {
        self.request("DELETE", path, body, &[])
    }
    fn request(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        headers: &[(&str, String)],
    ) -> Result<ClientResponse, Error> {
        self.request_typed(method, path, body, headers, "application/json")
    }
    fn request_typed(
        &self, method: &str, path: &str, body: &[u8],
        headers: &[(&str, String)], content_type: &str,
    ) -> Result<ClientResponse, Error> {
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.bytes().any(|b| b <= 32 || b >= 127 || b == b'#')
        {
            return Err(Error::BadRequest);
        }
        if body.len() > MAX_BODY {
            return Err(Error::PayloadTooLarge);
        }
        let deadline = Instant::now()
            .checked_add(self.timeout)
            .ok_or(Error::BadRequest)?;
        let stream = TcpStream::connect_timeout(&self.address, self.timeout)?;
        let mut stream = Timed { stream, deadline };
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: {content_type}\r\nAccept: {}\r\nAccept-Encoding: identity\r\nConnection: close\r\nContent-Length: {}\r\n",
            self.host,
            self.accept,
            body.len()
        )?;
        if let Some(token) = &self.bearer {
            write!(stream, "Authorization: {} {token}\r\n", self.scheme)?;
        }
        for (name, value) in headers {
            write!(stream, "{name}: {value}\r\n")?;
        }
        stream.write_all(b"\r\n")?;
        stream.write_all(body)?;
        let mut reader = BufReader::new(stream);
        if self.accept == "application/json, text/event-stream" {
            return read_mcp_response(&mut reader, self.response_limit);
        }
        read_response_limited(&mut reader, self.response_limit)
    }
}
struct Timed {
    stream: TcpStream,
    deadline: Instant,
}
impl Timed {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(io::ErrorKind::TimedOut.into())
    }
}
impl Read for Timed {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(bytes)
    }
}
impl Write for Timed {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
/// Parse a final GET/POST/PATCH response; informational responses and upgrades are rejected.
pub fn read_response<R: io::BufRead>(reader: &mut R) -> Result<ClientResponse, Error> {
    read_response_limited(reader, MAX_BODY)
}
fn read_response_headers<R: io::BufRead>(reader: &mut R) -> Result<(String, u16, Vec<super::Header>), Error> {
    let mut total = 0;
    let line = fields::next_line(reader, &mut total)?;
    let line = std::str::from_utf8(&line).map_err(|_| Error::BadRequest)?;
    let mut parts = line.splitn(3, ' ');
    let version = parts.next().ok_or(Error::BadRequest)?;
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(Error::UnsupportedVersion);
    }
    let code = parts.next().ok_or(Error::BadRequest)?;
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::BadRequest);
    }
    let status = code.parse::<u16>().map_err(|_| Error::BadRequest)?;
    if !(200..600).contains(&status)
        || parts
            .next()
            .is_none_or(|s| s.bytes().any(|b| b < 32 || b == 127))
    {
        return Err(Error::BadRequest);
    }
    let mut headers = Vec::<super::Header>::new();
    loop {
        let line = fields::next_line(reader, &mut total)?;
        if line.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return Err(Error::HeaderTooLarge);
        }
        let field = fields::field(&line)?;
        if matches!(
            field.name.as_str(),
            "content-length" | "transfer-encoding" | "content-encoding"
        ) && headers.iter().any(|h| h.name == field.name)
        {
            return Err(Error::BadRequest);
        }
        headers.push(field);
    }
    Ok((version.to_owned(), status, headers))
}
fn read_response_limited<R: io::BufRead>(reader: &mut R, limit: usize) -> Result<ClientResponse, Error> {
    let (version, status, headers) = read_response_headers(reader)?;
    read_response_body(reader, limit, &version, status, &headers)
}
fn read_response_body<R: io::BufRead>(reader: &mut R, limit: usize, version: &str, status: u16, headers: &[super::Header]) -> Result<ClientResponse, Error> {
    let value = |name| {
        headers
            .iter()
            .find(|h| h.name == name)
            .map(|h| h.value.as_slice())
    };
    let length = value("content-length");
    let coding = value("transfer-encoding");
    if length.is_some() && coding.is_some() {
        return Err(Error::BadRequest);
    }
    if value("content-encoding").is_some_and(|v| !v.eq_ignore_ascii_case(b"identity")) {
        return Err(Error::UnsupportedCoding);
    }
    if status == 204 || status == 304 {
        return Ok(ClientResponse {
            status,
            body: Vec::new(),
        });
    }
    let body = if let Some(coding) = coding {
        if version != "HTTP/1.1" || !coding.eq_ignore_ascii_case(b"chunked") {
            return Err(Error::UnsupportedCoding);
        }
        chunked::read_limited(reader, limit)?.0
    } else if let Some(length) = length {
        if length.is_empty() || !length.iter().all(u8::is_ascii_digit) {
            return Err(Error::BadRequest);
        }
        let length = std::str::from_utf8(length)
            .map_err(|_| Error::BadRequest)?
            .parse::<usize>()
            .map_err(|_| Error::PayloadTooLarge)?;
        if length > limit {
            return Err(Error::PayloadTooLarge);
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes)?;
        bytes
    } else {
        let mut bytes = Vec::new();
        reader.take((limit + 1) as u64).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(Error::PayloadTooLarge);
        }
        bytes
    };
    Ok(ClientResponse { status, body })
}

fn read_mcp_response<R: io::BufRead>(reader: &mut R, limit: usize) -> Result<ClientResponse, Error> {
    let (version, status, headers) = read_response_headers(reader)?;
    let types: Vec<_> = headers.iter().filter(|h| h.name == "content-type").collect();
    if types.len() != 1 { return Err(Error::BadRequest); }
    let kind = fields::trim(types[0].value.split(|b| *b == b';').next().ok_or(Error::BadRequest)?);
    let sse = kind.eq_ignore_ascii_case(b"text/event-stream");
    if !sse && !kind.eq_ignore_ascii_case(b"application/json") { return Err(Error::BadRequest); }
    let mut response = read_response_body(reader, limit, &version, status, &headers)?;
    if sse {
        response.body = crate::mcp::client::decode_events(&response.body).map_err(|_| Error::BadRequest)?;
    }
    Ok(response)
}

#[cfg(test)]
mod credential_tests {
    use super::*;
    #[test]
    fn rejects_unsafe_or_unbounded_bearer_credentials_before_network_io() {
        let address = "127.0.0.1:1".parse().unwrap();
        for token in [
            "",
            "=",
            "has space",
            "x\r\nInjected: yes",
            "x\0y",
            "a=b",
            "世界",
        ] {
            assert!(
                LocalClient::new(address, Duration::from_secs(1))
                    .unwrap()
                    .with_bearer(token)
                    .is_err()
            );
        }
        assert!(
            LocalClient::new(address, Duration::from_secs(1))
                .unwrap()
                .with_bearer(&"a".repeat(4097))
                .is_err()
        );
        assert!(
            LocalClient::new(address, Duration::from_secs(1))
                .unwrap()
                .with_bearer("abc.DEF_123-~+/==")
                .is_ok()
        );
    }
}

#[cfg(test)]
mod download_limits {
    use super::*;
    #[test]
    fn response_limits_apply_to_every_framing() {
        for response in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndata".as_slice(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ndata\r\n0\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\n\r\ndata".as_slice(),
        ] {
            assert_eq!(read_response_limited(&mut std::io::Cursor::new(response),4).unwrap().body,b"data");
            assert!(matches!(read_response_limited(&mut std::io::Cursor::new(response),3),Err(Error::PayloadTooLarge)));
        }
        let client=LocalClient::new("127.0.0.1:1".parse().unwrap(),Duration::from_secs(1)).unwrap();
        assert!(client.get_bytes("/diff",0).is_err());
        assert!(client.get_bytes("/diff",20_000_001).is_err());
        let response=b"HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\n\r\n";
        assert!(matches!(read_response(&mut std::io::Cursor::new(response)),Err(Error::PayloadTooLarge)));
    }
}
