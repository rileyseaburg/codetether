use super::{Outgoing, Request, Response, read_request, write_response};
use std::{
    io::{self, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Resource limits for the native HTTP listener.
#[derive(Clone, Copy)]
pub struct ServerConfig {
    pub workers: usize,
    pub pending: usize,
    pub timeout: Duration,
}
impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            workers: 4,
            pending: 16,
            timeout: Duration::from_secs(5),
        }
    }
}

/// Serve until shutdown is requested, then drain the bounded queue and join workers.
/// The listener must be bound by the caller; public deployment policy is separate.
pub fn serve<F, R>(
    listener: TcpListener,
    config: ServerConfig,
    shutdown: Arc<AtomicBool>,
    handler: F,
) -> io::Result<()>
where
    F: Fn(Request) -> R + Send + Sync + 'static,
    R: Into<Outgoing>,
{
    if config.workers == 0
        || config.workers > 256
        || config.pending > 4096
        || config.timeout.is_zero()
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    listener.set_nonblocking(true)?;
    let (sender, receiver) = mpsc::sync_channel::<TcpStream>(config.pending);
    let receiver = Arc::new(Mutex::new(receiver));
    let handler = Arc::new(handler);
    let mut workers = Vec::new();
    for _ in 0..config.workers {
        let receiver = receiver.clone();
        let handler = handler.clone();
        let shutdown = shutdown.clone();
        workers.push(thread::spawn(move || {
            loop {
                let stream = match receiver.lock() {
                    Ok(receiver) => receiver.recv(),
                    Err(_) => return,
                };
                let Ok(stream) = stream else {
                    return;
                };
                connection(stream, config.timeout, handler.as_ref(), &shutdown);
            }
        }));
    }
    let result = loop {
        if shutdown.load(Ordering::Acquire) {
            break Ok(());
        }
        match listener.accept() {
            Ok((stream, _)) => match sender.try_send(stream) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(mut stream)) => {
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
                    let _ = write_response(&mut stream, &Response::failure(503), false);
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    break Err(io::ErrorKind::BrokenPipe.into());
                }
            },
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => break Err(error),
        }
    };
    drop(sender);
    for worker in workers {
        let _ = worker.join();
    }
    result
}

fn connection<F, R>(stream: TcpStream, timeout: Duration, handler: &F, shutdown: &AtomicBool)
where
    F: Fn(Request) -> R,
    R: Into<Outgoing>,
{
    let mut reader = BufReader::new(Deadline {
        stream,
        until: Instant::now() + timeout,
    });
    let (response, head) = match read_request(&mut reader) {
        Ok(request) => {
            let head = request.method == "HEAD";
            let response =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(request).into()))
                    .unwrap_or_else(|_| Outgoing::Buffered(Response::failure(500)));
            (response, head)
        }
        Err(error) => (Outgoing::Buffered(Response::failure(error.status())), false),
    };
    reader.get_mut().until = Instant::now() + timeout;
    match response {
        Outgoing::Buffered(response) => {
            let _ = write_response(reader.get_mut(), &response, head);
        }
        Outgoing::Events(events) => {
            let writer = reader.get_mut();
            if writer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n").is_err() || head { return; }
            let _ = events.drive(shutdown, |bytes| {
                writer.until = Instant::now() + timeout;
                writer.write_all(bytes)?;
                writer.flush()
            });
        }
    }
}

struct Deadline {
    stream: TcpStream,
    until: Instant,
}
impl Deadline {
    fn remaining(&self) -> io::Result<Duration> {
        self.until
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}
impl Read for Deadline {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buffer)
    }
}
impl Write for Deadline {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buffer)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
