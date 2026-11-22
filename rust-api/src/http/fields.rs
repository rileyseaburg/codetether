use super::{Error, Header, MAX_LINE};
use std::io::BufRead;

pub(super) fn line<R: BufRead>(reader: &mut R, limit: usize) -> Result<Vec<u8>, Error> {
    let mut line = Vec::new();
    std::io::Read::take(&mut *reader, (limit + 1) as u64).read_until(b'\n', &mut line)?;
    if line.len() > limit {
        return Err(Error::HeaderTooLarge);
    }
    if !line.ends_with(b"\r\n") {
        return Err(Error::BadRequest);
    }
    line.truncate(line.len() - 2);
    Ok(line)
}
pub(super) fn token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}
pub(super) fn trim(mut value: &[u8]) -> &[u8] {
    while matches!(value.first(), Some(b' ' | b'\t')) {
        value = &value[1..];
    }
    while matches!(value.last(), Some(b' ' | b'\t')) {
        value = &value[..value.len() - 1];
    }
    value
}
pub(super) fn field(line: &[u8]) -> Result<Header, Error> {
    let colon = line
        .iter()
        .position(|byte| *byte == b':')
        .ok_or(Error::BadRequest)?;
    if colon == 0 || !line[..colon].iter().all(|byte| token(*byte)) {
        return Err(Error::BadRequest);
    }
    let value = trim(&line[colon + 1..]);
    if value
        .iter()
        .any(|byte| *byte < 32 && *byte != b'\t' || *byte == 127)
    {
        return Err(Error::BadRequest);
    }
    Ok(Header {
        name: String::from_utf8(line[..colon].to_ascii_lowercase())
            .map_err(|_| Error::BadRequest)?,
        value: value.to_vec(),
    })
}
pub(super) fn valid_host(value: &[u8]) -> bool {
    let Ok(host) = std::str::from_utf8(value) else {
        return false;
    };
    if let Some(ip) = host.strip_prefix('[') {
        let Some((ip, port)) = ip.split_once(']') else {
            return false;
        };
        return ip.parse::<std::net::Ipv6Addr>().is_ok()
            && (port.is_empty() || port.strip_prefix(':').is_some_and(valid_port));
    }
    let (name, port) = host
        .split_once(':')
        .map_or((host, None), |(n, p)| (n, Some(p)));
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        && port.is_none_or(valid_port)
}
fn valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

pub(super) fn extension(mut rest: &[u8]) -> Result<(), Error> {
    while !trim(rest).is_empty() {
        rest = trim(rest);
        if rest.first() != Some(&b';') {
            return Err(Error::BadRequest);
        }
        rest = trim(&rest[1..]);
        let length = rest.iter().take_while(|b| token(**b)).count();
        if length == 0 {
            return Err(Error::BadRequest);
        }
        rest = trim(&rest[length..]);
        if rest.first() != Some(&b'=') {
            continue;
        }
        rest = trim(&rest[1..]);
        if rest.first() == Some(&b'"') {
            rest = &rest[1..];
            loop {
                let byte = *rest.first().ok_or(Error::BadRequest)?;
                rest = &rest[1..];
                if byte == b'"' {
                    break;
                }
                let byte = if byte == b'\\' {
                    let b = *rest.first().ok_or(Error::BadRequest)?;
                    rest = &rest[1..];
                    b
                } else {
                    byte
                };
                if byte < 32 && byte != b'\t' || byte == 127 {
                    return Err(Error::BadRequest);
                }
            }
        } else {
            let length = rest.iter().take_while(|b| token(**b)).count();
            if length == 0 {
                return Err(Error::BadRequest);
            }
            rest = &rest[length..];
        }
    }
    Ok(())
}

pub(super) fn next_line<R: BufRead>(reader: &mut R, total: &mut usize) -> Result<Vec<u8>, Error> {
    let line = line(reader, MAX_LINE)?;
    *total += line.len() + 2;
    if *total > super::MAX_HEAD {
        return Err(Error::HeaderTooLarge);
    }
    Ok(line)
}
