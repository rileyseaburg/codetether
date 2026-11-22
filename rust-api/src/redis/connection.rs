use super::{Error, Reply, encode_command, read_reply};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

/// Local Redis transports; remote TCP needs the unresolved TLS implementation.
#[derive(Clone)]
pub enum Endpoint {
    Tcp(SocketAddr),
    #[cfg(unix)]
    Unix(std::path::PathBuf),
}

/// Client settings. Each operation has an independent connection and deadline.
#[derive(Clone)]
pub struct Client {
    endpoint: Endpoint,
    username: Option<String>,
    password: Option<String>,
    database: u32,
    timeout: Duration,
}
impl Client {
    /// Configure a local endpoint. No credentials are inferred from ambient env.
    pub fn new(endpoint: Endpoint) -> Result<Self, Error> {
        if matches!(&endpoint,Endpoint::Tcp(addr) if !addr.ip().is_loopback()) {
            return Err(Error::Configuration);
        }
        Ok(Self {
            endpoint,
            username: None,
            password: None,
            database: 0,
            timeout: Duration::from_secs(5),
        })
    }
    /// Explicit Redis ACL credentials, kept out of diagnostics.
    pub fn credentials(mut self, username: Option<String>, password: String) -> Self {
        self.username = username;
        self.password = Some(password);
        self
    }
    /// Select a Redis database (the default is zero).
    pub fn database(mut self, database: u32) -> Self {
        self.database = database;
        self
    }
    /// Send once. Uncertain write/read outcomes are never transparently retried.
    pub fn command(&self, args: &[&[u8]]) -> Result<Reply, Error> {
        execute(&mut self.connect()?, args)
    }
    fn connect(&self) -> Result<BufReader<Timed>, Error> {
        let socket = match &self.endpoint {
            Endpoint::Tcp(address) => Socket::Tcp(
                TcpStream::connect_timeout(address, self.timeout)
                    .map_err(|_| Error::Unavailable)?,
            ),
            #[cfg(unix)]
            Endpoint::Unix(path) => Socket::Unix(
                std::os::unix::net::UnixStream::connect(path).map_err(|_| Error::Unavailable)?,
            ),
        };
        let mut connection = BufReader::new(Timed {
            socket,
            until: Instant::now() + self.timeout,
        });
        if let Some(password) = &self.password {
            let mut auth = vec![b"AUTH".as_slice()];
            if let Some(username) = &self.username {
                auth.push(username.as_bytes());
            }
            auth.push(password.as_bytes());
            execute(&mut connection, &auth)?;
        }
        if self.database != 0 {
            execute(
                &mut connection,
                &[b"SELECT", self.database.to_string().as_bytes()],
            )?;
        }
        Ok(connection)
    }
    /// Dedicated RESP2 subscription connection; readiness is confirmed by ACK.
    pub fn subscribe(&self, channel: &str) -> Result<Subscription, Error> {
        if channel.is_empty() || channel.len() > 1024 {
            return Err(Error::Configuration);
        }
        let mut connection = self.connect()?;
        let reply = execute(&mut connection, &[b"SUBSCRIBE", channel.as_bytes()])?;
        if reply
            != Reply::Array(Some(vec![
                Reply::Bulk(Some(b"subscribe".to_vec())),
                Reply::Bulk(Some(channel.as_bytes().to_vec())),
                Reply::Integer(1),
            ]))
        {
            return Err(Error::Protocol);
        }
        Ok(Subscription {
            connection: Some(connection),
            channel: channel.as_bytes().to_vec(),
            frame_timeout: self.timeout,
        })
    }
    /// Verify the configured endpoint and credentials.
    pub fn ping(&self) -> Result<(), Error> {
        if self.command(&[b"PING"])? == Reply::Simple(b"PONG".to_vec()) {
            Ok(())
        } else {
            Err(Error::Protocol)
        }
    }
}
/// A dedicated subscription. Dropping it closes its Redis connection.
/// Pub/sub channels are global across Redis databases, as in Redis itself.
pub struct Subscription {
    connection: Option<BufReader<Timed>>,
    channel: Vec<u8>,
    frame_timeout: Duration,
}
impl Subscription {
    /// Wait for a message. Idle timeout is not a framing failure; once a frame
    /// starts, it must complete within the client's bounded frame deadline.
    /// Malformed, partial, or disconnected frames terminate this subscription.
    pub fn receive(&mut self, wait: Duration) -> Result<Option<Vec<u8>>, Error> {
        if wait.is_zero() || wait > Duration::from_secs(60) {
            return Err(Error::Configuration);
        }
        let result = self.read_next(wait);
        if result.is_err() {
            self.connection = None;
        }
        result
    }
    pub fn close(&mut self) {
        self.connection = None;
    }
    fn read_next(&mut self, wait: Duration) -> Result<Option<Vec<u8>>, Error> {
        let connection = self.connection.as_mut().ok_or(Error::Unavailable)?;
        connection.get_mut().until = Instant::now() + wait;
        match connection.fill_buf() {
            Ok([]) => return Err(Error::Unavailable),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Ok(None);
            }
            Err(_) => return Err(Error::Unavailable),
        }
        connection.get_mut().until = Instant::now() + self.frame_timeout;
        let Reply::Array(Some(parts)) = read_reply(connection)? else {
            return Err(Error::Protocol);
        };
        if parts.len() != 3
            || parts[0] != Reply::Bulk(Some(b"message".to_vec()))
            || parts[1] != Reply::Bulk(Some(self.channel.clone()))
        {
            return Err(Error::Protocol);
        }
        let mut parts = parts.into_iter();
        let Reply::Bulk(Some(payload)) = parts.nth(2).ok_or(Error::Protocol)? else {
            return Err(Error::Protocol);
        };
        Ok(Some(payload))
    }
}
fn execute(connection: &mut BufReader<Timed>, args: &[&[u8]]) -> Result<Reply, Error> {
    let bytes = encode_command(args)?;
    connection
        .get_mut()
        .write_all(&bytes)
        .map_err(|_| Error::OutcomeUnknown)?;
    match read_reply(connection).map_err(|_| Error::OutcomeUnknown)? {
        Reply::Error(error) => Err(error),
        reply => Ok(reply),
    }
}
enum Socket {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(std::os::unix::net::UnixStream),
}
struct Timed {
    socket: Socket,
    until: Instant,
}
impl Timed {
    fn remaining(&self) -> io::Result<Duration> {
        self.until
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}
impl Read for Timed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let timeout = self.remaining()?;
        match &mut self.socket {
            Socket::Tcp(stream) => {
                stream.set_read_timeout(Some(timeout))?;
                stream.read(buffer)
            }
            #[cfg(unix)]
            Socket::Unix(stream) => {
                stream.set_read_timeout(Some(timeout))?;
                stream.read(buffer)
            }
        }
    }
}
impl Write for Timed {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let timeout = self.remaining()?;
        match &mut self.socket {
            Socket::Tcp(stream) => {
                stream.set_write_timeout(Some(timeout))?;
                stream.write(buffer)
            }
            #[cfg(unix)]
            Socket::Unix(stream) => {
                stream.set_write_timeout(Some(timeout))?;
                stream.write(buffer)
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
