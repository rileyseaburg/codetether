use super::{Request, Response, read_request, write_response};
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
pub fn serve<F>(
    listener: TcpListener,
    config: ServerConfig,
    shutdown: Arc<AtomicBool>,
    handler: F,
) -> io::Result<()>
where
    F: Fn(Request) -> Response + Send + Sync + 'static,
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
        workers.push(thread::spawn(move || {
            loop {
                let stream = match receiver.lock() {
                    Ok(receiver) => receiver.recv(),
                    Err(_) => return,
                };
                let Ok(stream) = stream else {
                    return;
                };
                connection(stream, config.timeout, handler.as_ref());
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

fn connection<F: Fn(Request) -> Response>(stream: TcpStream, timeout: Duration, handler: &F) {
    let mut reader = BufReader::new(Deadline {
        stream,
        until: Instant::now() + timeout,
    });
    let (response, head) = match read_request(&mut reader) {
        Ok(request) => {
            let head = request.method == "HEAD";
            let response =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(request)))
                    .unwrap_or_else(|_| Response::failure(500));
            (response, head)
        }
        Err(error) => (Response::failure(error.status()), false),
    };
    reader.get_mut().until = Instant::now() + timeout;
    let _ = write_response(reader.get_mut(), &response, head);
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
