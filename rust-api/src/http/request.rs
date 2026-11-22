use super::{Error, MAX_BODY, MAX_HEADERS, chunked, fields};
use std::io::BufRead;

/// A header field; raw values may contain HTTP obs-text bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Header {
    pub name: String,
    pub value: Vec<u8>,
}
/// One fully framed request. No Debug implementation: headers can hold secrets.
pub struct Request {
    pub method: String,
    pub target: String,
    pub headers: Vec<Header>,
    pub trailers: Vec<Header>,
    pub body: Vec<u8>,
}
impl Request {
    /// Origin-form path without its query; percent decoding is a router concern.
    pub fn path(&self) -> &str {
        self.target
            .split_once('?')
            .map_or(&self.target, |(path, _)| path)
    }
    /// All values for a field, retaining duplicate-field information.
    pub fn header_values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a [u8]> {
        self.headers
            .iter()
            .filter(move |h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_slice())
    }
}

/// Read one HTTP/1.0 or HTTP/1.1 origin-form request within fixed size limits.
pub fn read_request<R: BufRead>(reader: &mut R) -> Result<Request, Error> {
    let mut total = 0;
    let first = fields::next_line(reader, &mut total)?;
    let first = std::str::from_utf8(&first).map_err(|_| Error::BadRequest)?;
    let parts: Vec<_> = first.split(' ').collect();
    if parts.len() != 3 || parts[0].is_empty() || !parts[0].bytes().all(fields::token) {
        return Err(Error::BadRequest);
    }
    let (method, target, version) = (parts[0], parts[1], parts[2]);
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(Error::UnsupportedVersion);
    }
    if !(target.starts_with('/') || method == "OPTIONS" && target == "*")
        || target.bytes().any(|b| b <= 32 || b >= 127 || b == b'#')
    {
        return Err(Error::BadRequest);
    }
    for (index, byte) in target.bytes().enumerate() {
        if byte == b'%'
            && !target
                .as_bytes()
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        {
            return Err(Error::BadRequest);
        }
    }
    let mut request = Request {
        method: method.into(),
        target: target.into(),
        headers: Vec::new(),
        trailers: Vec::new(),
        body: Vec::new(),
    };
    loop {
        let line = fields::next_line(reader, &mut total)?;
        if line.is_empty() {
            break;
        }
        if request.headers.len() >= MAX_HEADERS {
            return Err(Error::HeaderTooLarge);
        }
        let field = fields::field(&line)?;
        if matches!(
            field.name.as_str(),
            "host" | "content-length" | "transfer-encoding" | "authorization" | "expect"
        ) && request.header_values(&field.name).next().is_some()
        {
            return Err(Error::BadRequest);
        }
        request.headers.push(field);
    }
    match request.header_values("host").next() {
        Some(value) if !fields::valid_host(value) => return Err(Error::BadRequest),
        None if version == "HTTP/1.1" => return Err(Error::BadRequest),
        _ => {}
    }
    let length = request.header_values("content-length").next();
    let coding = request.header_values("transfer-encoding").next();
    if length.is_some() && coding.is_some() {
        return Err(Error::BadRequest);
    }
    if request.header_values("expect").next().is_some() {
        return Err(Error::ExpectationFailed);
    }
    if let Some(coding) = coding {
        if version == "HTTP/1.0" {
            return Err(Error::BadRequest);
        }
        let codings: Vec<_> = coding.split(|b| *b == b',').map(fields::trim).collect();
        if !codings
            .last()
            .is_some_and(|c| c.eq_ignore_ascii_case(b"chunked"))
        {
            return Err(Error::BadRequest);
        }
        if codings
            .iter()
            .filter(|c| c.eq_ignore_ascii_case(b"chunked"))
            .count()
            != 1
        {
            return Err(Error::BadRequest);
        }
        if codings.len() != 1 {
            return Err(Error::UnsupportedCoding);
        }
        (request.body, request.trailers) = chunked::read(reader)?;
    } else if let Some(length) = length {
        if length.is_empty() || !length.iter().all(u8::is_ascii_digit) {
            return Err(Error::BadRequest);
        }
        let length = std::str::from_utf8(length)
            .map_err(|_| Error::BadRequest)?
            .parse::<usize>()
            .map_err(|_| Error::PayloadTooLarge)?;
        if length > MAX_BODY {
            return Err(Error::PayloadTooLarge);
        }
        request.body.resize(length, 0);
        reader.read_exact(&mut request.body)?;
    }
    Ok(request)
}
