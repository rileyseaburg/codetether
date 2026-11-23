//! Pollable loopback SSE transport. No redirects, retries, or ambient credentials.
use super::{LocalClient, Timed, read_response_headers};
use crate::http::{
    Error, Header,
    event_decoder::{Decoder, Message},
    fields,
};
use std::{
    collections::VecDeque,
    io::{self, BufReader, Read, Write},
    net::{Shutdown, TcpStream},
    time::{Duration, Instant},
};

pub enum Poll {
    Pending,
    Message(Message),
    Closed,
}
enum Framing {
    Close,
    Length(u64),
    Chunked(Chunk),
}
enum Chunk {
    Size(Vec<u8>),
    Data(u64),
    End(u8),
    Trailers(Vec<u8>, usize),
    Done,
}
pub struct Connection {
    reader: BufReader<TcpStream>,
    buffered: VecDeque<u8>,
    framing: Framing,
    decoder: Decoder,
    deadline: Instant,
    closed: bool,
}
impl LocalClient {
    pub fn open_events(&self, path: &str, lifetime: Duration) -> Result<Connection, Error> {
        if !self.address.ip().is_loopback()
            || self.address.port() == 0
            || lifetime.is_zero()
            || lifetime > Duration::from_secs(900)
            || path.len() > 8192
            || !path.starts_with('/')
            || path.starts_with("//")
            || path.bytes().any(|b| b <= 32 || b >= 127 || b == b'#')
        {
            return Err(Error::BadRequest);
        }
        let deadline = Instant::now()
            .checked_add(lifetime)
            .ok_or(Error::BadRequest)?;
        let handshake = Instant::now()
            .checked_add(self.timeout)
            .ok_or(Error::BadRequest)?
            .min(deadline);
        let socket = TcpStream::connect_timeout(&self.address, self.timeout.min(lifetime))?;
        let mut stream = Timed {
            stream: socket,
            deadline: handshake,
        };
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\nAccept-Encoding: identity\r\nCache-Control: no-cache\r\nConnection: close\r\n",
            self.host
        )?;
        if let Some(token) = &self.bearer {
            write!(stream, "Authorization: {} {token}\r\n", self.scheme)?;
        }
        stream.write_all(b"\r\n")?;
        let mut reader = BufReader::new(stream);
        let (version, status, headers) = read_response_headers(&mut reader)?;
        if status != 200 {
            return Err(Error::BadRequest);
        }
        let framing = framing(&version, &headers)?;
        let buffered = reader.buffer().iter().copied().collect();
        let socket = reader.into_inner().stream;
        Ok(Connection {
            reader: BufReader::new(socket),
            buffered,
            framing,
            decoder: Decoder::new(2 * 1024 * 1024).map_err(|_| Error::BadRequest)?,
            deadline,
            closed: false,
        })
    }
}
fn framing(version: &str, headers: &[Header]) -> Result<Framing, Error> {
    let values = |name: &str| {
        headers
            .iter()
            .filter(move |h| h.name == name)
            .map(|h| h.value.as_slice())
            .collect::<Vec<_>>()
    };
    let types = values("content-type");
    if types.len() != 1
        || !types[0]
            .split(|b| *b == b';')
            .next()
            .is_some_and(|v| fields::trim(v).eq_ignore_ascii_case(b"text/event-stream"))
    {
        return Err(Error::BadRequest);
    }
    let coding = values("content-encoding");
    if coding.iter().any(|v| !v.eq_ignore_ascii_case(b"identity")) {
        return Err(Error::UnsupportedCoding);
    }
    let length = values("content-length");
    let transfer = values("transfer-encoding");
    if !length.is_empty() && !transfer.is_empty() {
        return Err(Error::BadRequest);
    }
    if let Some(transfer) = transfer.first() {
        if version != "HTTP/1.1" || !transfer.eq_ignore_ascii_case(b"chunked") {
            return Err(Error::UnsupportedCoding);
        }
        return Ok(Framing::Chunked(Chunk::Size(Vec::new())));
    }
    if let Some(length) = length.first() {
        if length.is_empty() || !length.iter().all(u8::is_ascii_digit) {
            return Err(Error::BadRequest);
        }
        return Ok(Framing::Length(
            std::str::from_utf8(length)
                .map_err(|_| Error::BadRequest)?
                .parse()
                .map_err(|_| Error::BadRequest)?,
        ));
    }
    Ok(Framing::Close)
}
impl Connection {
    /// Bounded work and at most 100 ms of idle socket wait. Pending lets the
    /// caller recheck identity, ownership, cancellation, and downstream demand.
    pub fn poll(&mut self) -> Result<Poll, Error> {
        if self.closed {
            return Ok(Poll::Closed);
        }
        let result = self.poll_open();
        if result.is_err() || matches!(result, Ok(Poll::Closed)) {
            self.close();
        }
        result
    }
    fn poll_open(&mut self) -> Result<Poll, Error> {
        let until = Instant::now() + Duration::from_millis(100);
        for _ in 0..65536 {
            let remaining = self
                .deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or(Error::Timeout)?;
            if matches!(
                self.framing,
                Framing::Length(0) | Framing::Chunked(Chunk::Done)
            ) {
                return Ok(Poll::Closed);
            }
            let byte = if let Some(byte) = self.buffered.pop_front() {
                byte
            } else {
                let Some(wait) = until
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                else {
                    return Ok(Poll::Pending);
                };
                self.reader
                    .get_mut()
                    .set_read_timeout(Some(wait.min(remaining)))?;
                let mut byte = [0];
                match self.reader.read(&mut byte) {
                    Ok(0) => {
                        return if matches!(self.framing, Framing::Close) {
                            Ok(Poll::Closed)
                        } else {
                            Err(Error::BadRequest)
                        };
                    }
                    Ok(_) => byte[0],
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        return Ok(Poll::Pending);
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            let data = match &mut self.framing {
                Framing::Close => Some(byte),
                Framing::Length(left) => {
                    *left -= 1;
                    Some(byte)
                }
                Framing::Chunked(state) => chunk_byte(state, byte)?,
            };
            if let Some(byte) = data
                && let Some(message) = self.decoder.push(byte).map_err(|_| Error::BadRequest)?
            {
                return Ok(Poll::Message(message));
            }
        }
        Ok(Poll::Pending)
    }
    fn close(&mut self) {
        self.closed = true;
        self.decoder.finish();
        let _ = self.reader.get_ref().shutdown(Shutdown::Both);
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}
fn chunk_byte(state: &mut Chunk, byte: u8) -> Result<Option<u8>, Error> {
    match state {
        Chunk::Size(line) => {
            if line.len() >= 8192 {
                return Err(Error::HeaderTooLarge);
            }
            line.push(byte);
            if byte == b'\n' {
                if !line.ends_with(b"\r\n") {
                    return Err(Error::BadRequest);
                }
                line.truncate(line.len() - 2);
                let digits = line.iter().take_while(|b| b.is_ascii_hexdigit()).count();
                if digits == 0 {
                    return Err(Error::BadRequest);
                }
                fields::extension(&line[digits..])?;
                let size = u64::from_str_radix(
                    std::str::from_utf8(&line[..digits]).map_err(|_| Error::BadRequest)?,
                    16,
                )
                .map_err(|_| Error::BadRequest)?;
                *state = if size == 0 {
                    Chunk::Trailers(Vec::new(), 0)
                } else {
                    Chunk::Data(size)
                };
            }
        }
        Chunk::Data(left) => {
            *left -= 1;
            if *left == 0 {
                *state = Chunk::End(0);
            }
            return Ok(Some(byte));
        }
        Chunk::End(position) => {
            if byte != if *position == 0 { b'\r' } else { b'\n' } {
                return Err(Error::BadRequest);
            }
            if *position == 0 {
                *position = 1;
            } else {
                *state = Chunk::Size(Vec::new());
            }
        }
        Chunk::Trailers(line, total) => {
            *total += 1;
            if *total > 32768 || line.len() >= 8192 {
                return Err(Error::HeaderTooLarge);
            }
            line.push(byte);
            if byte == b'\n' {
                if !line.ends_with(b"\r\n") {
                    return Err(Error::BadRequest);
                }
                line.truncate(line.len() - 2);
                if line.is_empty() {
                    *state = Chunk::Done;
                } else {
                    let field = fields::field(line)?;
                    if matches!(
                        field.name.as_str(),
                        "content-length"
                            | "transfer-encoding"
                            | "content-type"
                            | "content-encoding"
                            | "authorization"
                            | "proxy-authorization"
                            | "cookie"
                            | "host"
                            | "connection"
                            | "trailer"
                    ) {
                        return Err(Error::BadRequest);
                    }
                    line.clear();
                }
            }
        }
        Chunk::Done => return Err(Error::BadRequest),
    }
    Ok(None)
}
