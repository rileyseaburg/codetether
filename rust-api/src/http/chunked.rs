use super::{Error, Header, MAX_BODY, MAX_HEADERS, fields};
use std::io::BufRead;

pub(super) fn read<R: BufRead>(reader: &mut R) -> Result<(Vec<u8>, Vec<Header>), Error> {
    read_limited(reader, MAX_BODY)
}
pub(super) fn read_limited<R: BufRead>(reader: &mut R, limit: usize) -> Result<(Vec<u8>, Vec<Header>), Error> {
    let mut body = Vec::new();
    let mut total = 0;
    loop {
        let line = fields::next_line(reader, &mut total)?;
        let digits = line.iter().take_while(|b| b.is_ascii_hexdigit()).count();
        if digits == 0 {
            return Err(Error::BadRequest);
        }
        fields::extension(&line[digits..])?;
        let size = usize::from_str_radix(
            std::str::from_utf8(&line[..digits]).map_err(|_| Error::BadRequest)?,
            16,
        )
        .map_err(|_| Error::PayloadTooLarge)?;
        if size > limit - body.len() {
            return Err(Error::PayloadTooLarge);
        }
        if size == 0 {
            break;
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..])?;
        let mut end = [0; 2];
        reader.read_exact(&mut end)?;
        if end != *b"\r\n" {
            return Err(Error::BadRequest);
        }
    }
    let mut trailers = Vec::new();
    loop {
        let line = fields::next_line(reader, &mut total)?;
        if line.is_empty() {
            break;
        }
        if trailers.len() >= MAX_HEADERS {
            return Err(Error::HeaderTooLarge);
        }
        let field = fields::field(&line)?;
        if matches!(
            field.name.as_str(),
            "host"
                | "content-length"
                | "transfer-encoding"
                | "authorization"
                | "proxy-authorization"
                | "cookie"
                | "content-type"
                | "content-encoding"
                | "connection"
                | "trailer"
                | "expect"
        ) {
            return Err(Error::BadRequest);
        }
        trailers.push(field);
    }
    Ok((body, trailers))
}
