use super::fields;
use crate::json;
use std::io::{self, Write};

/// HTTP response before framing. The transport owns connection/body framing.
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}
impl Response {
    /// Encode an API JSON response; handlers do not calculate content length.
    pub fn json(status: u16, value: &json::Value) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: json::encode(value).into_bytes(),
        }
    }
    pub(super) fn failure(status: u16) -> Self {
        // A malformed or overloaded request may not have a known method yet.
        // An empty response also preserves HEAD semantics in that case.
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}
/// Write an HTTP/1.1 response with explicit close semantics, suppressing HEAD bodies.
/// Invalid handler-supplied headers are rejected before any bytes are written.
pub fn write_response<W: Write>(writer: &mut W, response: &Response, head: bool) -> io::Result<()> {
    write_head(writer, response, response.body.len() as u64)?;
    let no_body = matches!(response.status, 204 | 205 | 304);
    if !head && !no_body {
        writer.write_all(&response.body)?;
    }
    writer.flush()
}
pub(super) fn write_head<W: Write>(
    writer: &mut W,
    response: &Response,
    length: u64,
) -> io::Result<()> {
    if !(200..600).contains(&response.status) || response.headers.len() > 100 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for (name, value) in &response.headers {
        if name.is_empty()
            || !name.bytes().all(fields::token)
            || value.len() > 8192
            || value.bytes().any(|b| b < 32 && b != b'\t' || b == 127)
            || ["content-length", "transfer-encoding", "connection"]
                .iter()
                .any(|reserved| name.eq_ignore_ascii_case(reserved))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    let no_body = matches!(response.status, 204 | 205 | 304);
    write!(
        writer,
        "HTTP/1.1 {} {}\r\nConnection: close\r\n",
        response.status,
        reason(response.status)
    )?;
    if !matches!(response.status, 204 | 304) {
        write!(
            writer,
            "Content-Length: {}\r\n",
            if no_body { 0 } else { length }
        )?;
    }
    for (name, value) in &response.headers {
        write!(writer, "{name}: {value}\r\n")?;
    }
    writer.write_all(b"\r\n")?;
    Ok(())
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        410 => "Gone",
        413 => "Content Too Large",
        417 => "Expectation Failed",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}
