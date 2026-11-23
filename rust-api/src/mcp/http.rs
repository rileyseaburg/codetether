//! Incoming HTTP request validation. Does not authenticate callers or execute
//! tools. Routes must authorize the returned request before dispatch.
use super::{Request, failure};
use crate::{
    http::{Request as HttpRequest, Response},
    json::Value,
};

/// Exact configured Origin allowlist; absent Origin is permitted for nonbrowser
/// clients. No trust is derived from Host, forwarded headers or client metadata.
pub fn parse(request: &HttpRequest, allowed_origins: &[&str]) -> Result<Request, Response> {
    let reject =
        |status, code, message| Response::json(status, &failure(None, code, message).to_value());
    let origins: Vec<_> = request.header_values("origin").collect();
    if !origins.is_empty()
        && !matches!(origins.as_slice(), [origin] if allowed_origins.iter().any(|allowed| allowed.as_bytes() == *origin))
    {
        return Err(reject(403, -32600, "Origin not allowed"));
    }
    if request.method != "POST" {
        let mut response = reject(405, -32600, "POST required");
        response.headers.push(("Allow".into(), "POST".into()));
        return Err(response);
    }
    let content_type = single(request, "content-type").ok();
    if !content_type.is_some_and(|v| {
        v.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
    }) {
        return Err(reject(415, -32600, "application/json required"));
    }
    let text =
        std::str::from_utf8(&request.body).map_err(|_| reject(400, -32700, "Parse error"))?;
    let call =
        Request::parse_unversioned(text).map_err(|error| Response::json(400, &error.to_value()))?;
    let mismatch = || {
        Response::json(
            400,
            &failure(Some(call.id.clone()), -32020, "Header mismatch").to_value(),
        )
    };
    let Some(Value::String(version)) = call.metadata.get(super::PROTOCOL_VERSION) else {
        unreachable!()
    };
    for (header, expected) in [
        ("mcp-protocol-version", version.as_str()),
        ("mcp-method", call.method.as_str()),
    ] {
        if single(request, header).ok() != Some(expected) {
            return Err(mismatch());
        }
    }
    let name_key = match call.method.as_str() {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(key) = name_key {
        let Some(Value::String(expected)) = call.params.get(key) else {
            return Err(Response::json(
                400,
                &failure(Some(call.id.clone()), -32602, "Invalid params").to_value(),
            ));
        };
        if single(request, "mcp-name")
            .ok()
            .and_then(decode_header)
            .as_deref()
            != Some(expected.as_str())
        {
            return Err(mismatch());
        }
    }
    call.require_current()
        .map_err(|error| Response::json(400, &error.to_value()))?;
    Ok(call)
}

fn single<'a>(request: &'a HttpRequest, name: &'a str) -> Result<&'a str, ()> {
    let mut values = request.header_values(name);
    let value = std::str::from_utf8(values.next().ok_or(())?).map_err(|_| ())?;
    if values.next().is_some() || !value.bytes().all(|b| b == b'\t' || (32..=126).contains(&b)) {
        return Err(());
    }
    Ok(value)
}

/// Decode the standard case-sensitive sentinel, never recursively. Reject
/// invalid padding, nonzero unused bits, and non-UTF-8 decoded data.
fn decode_header(value: &str) -> Option<String> {
    if let Some(encoded) = value
        .strip_prefix("=?base64?")
        .and_then(|s| s.strip_suffix("?="))
    {
        if !encoded.len().is_multiple_of(4) {
            return None;
        }
        let body = encoded.trim_end_matches('=');
        let pad = encoded.len() - body.len();
        if pad > 2 || body.len() % 4 == 1 || pad != (4 - body.len() % 4) % 4 {
            return None;
        }
        let mut output = Vec::with_capacity(body.len() * 3 / 4);
        let (mut acc, mut bits) = (0_u32, 0);
        for b in body.bytes() {
            let n = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            acc = (acc << 6) | u32::from(n);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                output.push((acc >> bits) as u8);
            }
        }
        if bits > 0 && acc & ((1 << bits) - 1) != 0 {
            return None;
        }
        String::from_utf8(output).ok()
    } else if value.trim_matches([' ', '\t']) == value
        && value.bytes().all(|b| b == b'\t' || (32..=126).contains(&b))
    {
        Some(value.into())
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
