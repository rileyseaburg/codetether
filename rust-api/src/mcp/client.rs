//! Bounded MCP client for the local CodeTether API or an explicit local gateway.
//! No session handshake, redirects, implicit credentials, or automatic retries.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unavailable,
    OutcomeUnknown,
    Rpc(i64),
}
pub struct Client {
    http: LocalClient,
    next: u64,
}
impl Client {
    pub fn new(address: SocketAddr, bearer: &str, timeout: Duration) -> Result<Self, Error> {
        if address.port() == 0 || timeout > Duration::from_secs(60) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            http: LocalClient::new(address, timeout)
                .and_then(|c| c.with_bearer(bearer))
                .map_err(|_| Error::Invalid)?,
            next: 0,
        })
    }
    pub fn discover(&mut self) -> Result<Object, Error> {
        self.request("server/discover", None, Object::new())
    }
    pub fn list(&mut self, cursor: Option<&str>) -> Result<Object, Error> {
        let mut params = Object::new();
        if let Some(cursor) = cursor {
            if cursor.len() > 16384 {
                return Err(Error::Invalid);
            }
            params.insert("cursor".into(), Value::String(cursor.into()));
        }
        self.request("tools/list", None, params)
    }
    pub fn call(&mut self, name: &str, args: Object) -> Result<Object, Error> {
        if name.is_empty() || name.len() > 512 || name.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        self.request(
            "tools/call",
            Some(name),
            Object::from([
                ("name".into(), Value::String(name.into())),
                ("arguments".into(), Value::Object(args)),
            ]),
        )
    }
    fn request(
        &mut self,
        method: &str,
        name: Option<&str>,
        mut params: Object,
    ) -> Result<Object, Error> {
        self.next = self.next.checked_add(1).ok_or(Error::Invalid)?;
        let id = Value::String(format!("ct-mcp-{}", self.next));
        params.insert(
            "_meta".into(),
            Value::Object(Object::from([
                (
                    super::PROTOCOL_VERSION.into(),
                    Value::String(super::VERSION.into()),
                ),
                (
                    super::CLIENT_CAPABILITIES.into(),
                    Value::Object(Object::new()),
                ),
            ])),
        );
        let body = json::encode(&Value::Object(Object::from([
            ("jsonrpc".into(), Value::String("2.0".into())),
            ("id".into(), id.clone()),
            ("method".into(), Value::String(method.into())),
            ("params".into(), Value::Object(params)),
        ])));
        if body.len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        let unknown = if method == "tools/call" {
            Error::OutcomeUnknown
        } else {
            Error::Unavailable
        };
        let response = self
            .http
            .post_mcp_json(method, name, body.as_bytes())
            .map_err(|_| unknown)?;
        if response.status != 200 && !(400..500).contains(&response.status) {
            return Err(unknown);
        }
        let Some(Value::Object(envelope)) = std::str::from_utf8(&response.body)
            .ok()
            .and_then(|s| json::parse(s).ok())
        else {
            return Err(unknown);
        };
        if envelope.get("jsonrpc") != Some(&Value::String("2.0".into()))
            || envelope.get("id") != Some(&id)
        {
            return Err(unknown);
        }
        match (envelope.get("result"), envelope.get("error")) {
            (Some(Value::Object(result)), None)
                if response.status == 200
                    && matches!(result.get("resultType"), Some(Value::String(kind)) if kind == "complete" || kind == "input_required") =>
            {
                Ok(result.clone())
            }
            (None, Some(Value::Object(error))) => match (error.get("code"), error.get("message")) {
                (Some(Value::Number(code)), Some(Value::String(_))) => {
                    Err(Error::Rpc(code.as_str().parse().map_err(|_| unknown)?))
                }
                _ => Err(unknown),
            },
            _ => Err(unknown),
        }
    }
}

// Finite request-scoped streams only; the HTTP layer bounds total bytes and time.
pub(crate) fn decode_events(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let mut decoder =
        crate::http::event_decoder::Decoder::new(1024 * 1024).map_err(|_| Error::Unavailable)?;
    let mut result = None;
    for &byte in bytes {
        if let Some(message) = decoder.push(byte).map_err(|_| Error::Unavailable)? {
            if message.event != "message" {
                continue;
            }
            let Value::Object(value) =
                json::parse(&message.data).map_err(|_| Error::Unavailable)?
            else {
                return Err(Error::Unavailable);
            };
            if value.get("jsonrpc") != Some(&Value::String("2.0".into())) || result.is_some() {
                return Err(Error::Unavailable);
            }
            if value.get("id").is_some() {
                if value.get("method").is_some() {
                    return Err(Error::Unavailable);
                }
                result = Some(message.data.into_bytes());
            } else if !matches!(value.get("method"), Some(Value::String(method)) if method.starts_with("notifications/"))
                || value.get("result").is_some()
                || value.get("error").is_some()
            {
                return Err(Error::Unavailable);
            }
        }
    }
    result.ok_or(Error::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
    };

    fn exchange(
        status: u16,
        kind: &str,
        body: &str,
        chunked: bool,
    ) -> (Result<Object, Error>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let body = body.to_owned();
        let kind = kind.to_owned();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = value.trim().parse::<usize>().unwrap();
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut input = vec![0; length];
            reader.read_exact(&mut input).unwrap();
            request.push_str(std::str::from_utf8(&input).unwrap());
            let framing = if chunked {
                "Transfer-Encoding: chunked".into()
            } else {
                format!("Content-Length: {}", body.len())
            };
            write!(
                socket,
                "HTTP/1.1 {status} Response\r\nContent-Type: {kind}\r\n{framing}\r\n\r\n"
            )
            .unwrap();
            if chunked {
                write!(socket, "{:x}\r\n{body}\r\n0\r\n\r\n", body.len()).unwrap();
            } else {
                socket.write_all(body.as_bytes()).unwrap();
            }
            request
        });
        let result = Client::new(address, "test.token", Duration::from_secs(5))
            .unwrap()
            .call(
                "calculate",
                Object::from([("text".into(), Value::String("2+3".into()))]),
            );
        (result, server.join().unwrap())
    }

    const RESULT: &str =
        r#"{"jsonrpc":"2.0","id":"ct-mcp-1","result":{"resultType":"complete","isError":false}}"#;

    #[test]
    fn json_call_carries_current_protocol_and_authority() {
        let (result, wire) = exchange(200, "application/json", RESULT, false);
        assert!(result.is_ok());
        assert!(wire.starts_with("POST /mcp HTTP/1.1\r\n"));
        assert!(wire.contains("Accept: application/json, text/event-stream\r\n"));
        assert!(wire.contains("Authorization: Bearer test.token\r\n"));
        let (headers, body) = wire.split_once("\r\n\r\n").unwrap();
        let request = crate::mcp::Request::parse(body).unwrap();
        assert_eq!(request.method, "tools/call");
        assert!(headers.contains(&format!("Mcp-Protocol-Version: {}", super::super::VERSION)));
        assert!(headers.contains("Mcp-Method: tools/call"));
        assert!(headers.contains("Mcp-Name: =?base64?Y2FsY3VsYXRl?="));
    }

    #[test]
    fn chunked_event_stream_accepts_progress_and_final_response() {
        let stream = format!(
            ": keepalive\r\n\r\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{{}}}}\r\n\r\ndata: {RESULT}\r\n\r\n"
        );
        assert!(
            exchange(200, "text/event-stream; charset=utf-8", &stream, true)
                .0
                .is_ok()
        );
        assert!(
            decode_events(b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ask\"}\n\n").is_err()
        );
        assert!(decode_events(format!("data: {RESULT}\n\ndata: {RESULT}\n\n").as_bytes()).is_err());
        assert!(decode_events(b": nothing\n\n").is_err());
    }

    #[test]
    fn tool_calls_preserve_uncertainty_and_report_rpc_errors() {
        for (status, kind, body) in [
            (302, "application/json", RESULT),
            (200, "text/html", RESULT),
            (200, "application/json", "broken"),
            (
                200,
                "application/json",
                r#"{"jsonrpc":"2.0","id":"other","result":{}}"#,
            ),
            (
                200,
                "application/json",
                r#"{"jsonrpc":"2.0","id":"ct-mcp-1","result":{}}"#,
            ),
        ] {
            assert_eq!(
                exchange(status, kind, body, false).0,
                Err(Error::OutcomeUnknown)
            );
        }
        let error = r#"{"jsonrpc":"2.0","id":"ct-mcp-1","error":{"code":-32602,"message":"Invalid params"}}"#;
        assert_eq!(
            exchange(400, "application/json", error, false).0,
            Err(Error::Rpc(-32602))
        );
        assert!(
            Client::new(
                "192.0.2.1:80".parse().unwrap(),
                "token",
                Duration::from_secs(1)
            )
            .is_err()
        );
        assert!(
            Client::new(
                "127.0.0.1:80".parse().unwrap(),
                "token\r\ninjected",
                Duration::from_secs(1)
            )
            .is_err()
        );
    }
}
