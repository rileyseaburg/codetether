use super::Error;
use std::io::{BufRead, Read, Write};

/// RESP values. Payloads intentionally have no Debug representation.
#[derive(Clone, PartialEq, Eq)]
pub enum Reply {
    Simple(Vec<u8>),
    Integer(i64),
    Bulk(Option<Vec<u8>>),
    Array(Option<Vec<Reply>>),
    Error(Error),
}

/// Encode binary-safe command arguments; no interpolation or inline commands.
pub fn encode_command(args: &[&[u8]]) -> Result<Vec<u8>, Error> {
    if args.is_empty()
        || args.len() > 10000
        || args.iter().map(|a| a.len()).sum::<usize>() > 8 * 1024 * 1024
    {
        return Err(Error::Limit);
    }
    let mut bytes = Vec::new();
    write!(bytes, "*{}\r\n", args.len()).map_err(|_| Error::Protocol)?;
    for arg in args {
        write!(bytes, "${}\r\n", arg.len()).map_err(|_| Error::Protocol)?;
        bytes.extend_from_slice(arg);
        bytes.extend_from_slice(b"\r\n");
    }
    Ok(bytes)
}

/// Decode a response with aggregate byte, element and nesting budgets.
pub fn read_reply<R: BufRead>(reader: &mut R) -> Result<Reply, Error> {
    decode(reader, &mut (16 * 1024 * 1024), &mut 100000, 0)
}
fn line<R: BufRead>(reader: &mut R, bytes: &mut usize) -> Result<Vec<u8>, Error> {
    let mut line = Vec::new();
    Read::take(&mut *reader, 4097.min(*bytes) as u64)
        .read_until(b'\n', &mut line)
        .map_err(|_| Error::OutcomeUnknown)?;
    if line.len() > 4096 {
        return Err(Error::Limit);
    }
    *bytes = bytes.checked_sub(line.len()).ok_or(Error::Limit)?;
    if !line.ends_with(b"\r\n") {
        return Err(Error::Protocol);
    }
    line.truncate(line.len() - 2);
    if line.contains(&b'\r') || line.contains(&b'\n') {
        return Err(Error::Protocol);
    }
    Ok(line)
}
fn number(text: &[u8]) -> Result<i64, Error> {
    std::str::from_utf8(text)
        .map_err(|_| Error::Protocol)?
        .parse()
        .map_err(|_| Error::Protocol)
}
fn decode<R: BufRead>(
    reader: &mut R,
    bytes: &mut usize,
    elements: &mut usize,
    depth: usize,
) -> Result<Reply, Error> {
    if depth > 32 || *elements == 0 {
        return Err(Error::Limit);
    }
    *elements -= 1;
    let header = line(reader, bytes)?;
    let (&kind, text) = header.split_first().ok_or(Error::Protocol)?;
    match kind {
        b'+' => Ok(Reply::Simple(text.to_vec())),
        b'-' => Ok(Reply::Error(match text.split(|b| *b == b' ').next() {
            Some(b"NOAUTH" | b"WRONGPASS" | b"NOPERM") => Error::Authentication,
            Some(b"WRONGTYPE") => Error::WrongType,
            _ => Error::Server,
        })),
        b':' => number(text).map(Reply::Integer),
        b'$' => {
            let size = number(text)?;
            if size == -1 {
                return Ok(Reply::Bulk(None));
            }
            let size = usize::try_from(size).map_err(|_| Error::Protocol)?;
            if size > 8 * 1024 * 1024 || size + 2 > *bytes {
                return Err(Error::Limit);
            }
            *bytes -= size + 2;
            let mut value = vec![0; size];
            reader
                .read_exact(&mut value)
                .map_err(|_| Error::OutcomeUnknown)?;
            let mut end = [0; 2];
            reader
                .read_exact(&mut end)
                .map_err(|_| Error::OutcomeUnknown)?;
            if end != *b"\r\n" {
                return Err(Error::Protocol);
            }
            Ok(Reply::Bulk(Some(value)))
        }
        b'*' => {
            let size = number(text)?;
            if size == -1 {
                return Ok(Reply::Array(None));
            }
            let size = usize::try_from(size).map_err(|_| Error::Protocol)?;
            if size > *elements || size > *bytes / 3 {
                return Err(Error::Limit);
            }
            let mut values = Vec::with_capacity(size);
            for _ in 0..size {
                values.push(decode(reader, bytes, elements, depth + 1)?);
            }
            Ok(Reply::Array(Some(values)))
        }
        _ => Err(Error::Protocol),
    }
}
