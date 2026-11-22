use super::{Error, Fields, Session, Transaction, parameter, wire};
use std::{net::Shutdown, time::Instant};

impl Session {
    /// Execute trusted migration SQL using PostgreSQL's simple-query protocol.
    /// Values from requests must use `query` bind parameters instead. Statements
    /// are parsed by PostgreSQL, including dollar-quoted function bodies.
    pub fn batch(&mut self, sql: &str) -> Result<Transaction, Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        if sql.len() > 16 * 1024 * 1024 {
            return Err(Error::Limit);
        }
        let mut body = Vec::new();
        wire::cstring(&mut body, sql)?;
        let mut packet = vec![b'Q'];
        packet.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
        packet.extend(body);
        let result = self.execute_batch(&packet);
        if result.is_err() {
            self.closed = true;
            let _ = self.socket.shutdown(Shutdown::Both);
        }
        result
    }

    fn execute_batch(&mut self, packet: &[u8]) -> Result<Transaction, Error> {
        let deadline = Instant::now() + self.timeout;
        self.send(packet, deadline)?;
        let (mut budget, mut completed, mut rows) = (0, 0, 0);
        let mut columns = None;
        loop {
            let (tag, body) = self.receive(deadline, &mut budget)?;
            let mut fields = Fields(&body);
            match tag {
                b'T' if columns.is_none() => {
                    let count = fields.u16()?;
                    if count > 1024 {
                        return Err(Error::Limit);
                    }
                    for _ in 0..count {
                        fields.string()?;
                        fields.take(16)?;
                        if fields.u16()? != 0 {
                            return Err(Error::Protocol);
                        }
                    }
                    fields.end()?;
                    columns = Some(count);
                }
                b'D' if columns.is_some() => {
                    let count = fields.u16()?;
                    if Some(count) != columns {
                        return Err(Error::Protocol);
                    }
                    rows += 1;
                    if rows > 100_000 {
                        return Err(Error::Limit);
                    }
                    for _ in 0..count {
                        match fields.i32()? {
                            -1 => (),
                            n if n >= 0 => {
                                std::str::from_utf8(fields.take(n as usize)?)
                                    .map_err(|_| Error::Protocol)?;
                            }
                            _ => return Err(Error::Protocol),
                        }
                    }
                    fields.end()?;
                }
                b'C' => {
                    fields.string()?;
                    fields.end()?;
                    columns = None;
                    completed += 1;
                }
                b'I' if columns.is_none() => {
                    fields.end()?;
                    completed += 1;
                }
                b'Z' if completed > 0 && columns.is_none() => {
                    return match body.as_slice() {
                        b"I" => Ok(Transaction::Idle),
                        b"T" => Ok(Transaction::InTransaction),
                        b"E" => Ok(Transaction::Failed),
                        _ => Err(Error::Protocol),
                    };
                }
                b'S' => {
                    parameter(&body)?;
                }
                b'N' => {
                    wire::server_error(&body)?;
                }
                b'E' => return Err(wire::server_error(&body)?),
                _ => return Err(Error::Protocol),
            }
        }
    }
}
