use super::{Outgoing, Request, Response, events::EventStream, read_request, write_response};
use std::{
    io::{self, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Resource limits for the native HTTP listener.
#[derive(Clone, Copy)]
pub struct ServerConfig {
    /// Workers in each of the independent request and event-stream pools.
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
    let (streams, stream_workers) = StreamDispatch::start(config, shutdown.clone());
    let mut workers = Vec::new();
    for _ in 0..config.workers {
        let receiver = receiver.clone();
        let handler = handler.clone();
        let streams = streams.clone();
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
                connection(stream, config.timeout, handler.as_ref(), &streams, &shutdown);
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
    shutdown.store(true, Ordering::Release);
    drop(sender);
    for worker in workers {
        let _ = worker.join();
    }
    drop(streams);
    for worker in stream_workers {
        let _ = worker.join();
    }
    result
}

fn connection<F, R>(stream: TcpStream, timeout: Duration, handler: &F, streams: &StreamDispatch, shutdown: &AtomicBool)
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
        Outgoing::Download(download) => {
            let _ = download.drive(head, shutdown, |bytes| {
                reader.get_mut().until = Instant::now() + timeout;
                reader.get_mut().write_all(bytes)?;
                reader.get_mut().flush()
            });
        }
        Outgoing::Events(events) => {
            if head {
                let _ = reader.get_mut().write_all(EVENT_HEADERS);
                return;
            }
            if let Err(job) = streams.submit(reader.into_inner(), events) {
                let (mut writer, _events) = *job;
                let _ = write_response(&mut writer, &Response::failure(503), false);
            }
        }
    }
}

const EVENT_HEADERS: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n";

struct StreamPermit(Arc<AtomicUsize>);
impl Drop for StreamPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
struct StreamJob {
    writer: Deadline,
    events: EventStream,
    _permit: StreamPermit,
}
#[derive(Clone)]
struct StreamDispatch {
    sender: mpsc::SyncSender<StreamJob>,
    active: Arc<AtomicUsize>,
    limit: usize,
}
impl StreamDispatch {
    fn start(
        config: ServerConfig,
        shutdown: Arc<AtomicBool>,
    ) -> (Self, Vec<thread::JoinHandle<()>>) {
        let (sender, receiver) = mpsc::sync_channel::<StreamJob>(config.workers);
        let receiver = Arc::new(Mutex::new(receiver));
        let active = Arc::new(AtomicUsize::new(0));
        let workers = (0..config.workers)
            .map(|_| {
                let receiver = receiver.clone();
                let shutdown = shutdown.clone();
                thread::spawn(move || {
                    loop {
                        let job = match receiver.lock() {
                            Ok(receiver) => receiver.recv(),
                            Err(_) => return,
                        };
                        let Ok(mut job) = job else {
                            return;
                        };
                        job.writer.until = Instant::now() + config.timeout;
                        if job.writer.write_all(EVENT_HEADERS).is_err() {
                            continue;
                        }
                        let _ = job.events.drive(&shutdown, |bytes| {
                            job.writer.until = Instant::now() + config.timeout;
                            job.writer.write_all(bytes)?;
                            job.writer.flush()
                        });
                    }
                })
            })
            .collect();
        (
            Self {
                sender,
                active,
                limit: config.workers,
            },
            workers,
        )
    }
    fn submit(
        &self,
        writer: Deadline,
        events: EventStream,
    ) -> Result<(), Box<(Deadline, EventStream)>> {
        if self
            .active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < self.limit).then_some(count + 1)
            })
            .is_err()
        {
            return Err(Box::new((writer, events)));
        }
        let job = StreamJob {
            writer,
            events,
            _permit: StreamPermit(self.active.clone()),
        };
        if let Err(error) = self.sender.try_send(job) {
            let job = match error {
                mpsc::TrySendError::Full(job) | mpsc::TrySendError::Disconnected(job) => job,
            };
            let StreamJob {
                writer,
                events,
                _permit,
            } = job;
            return Err(Box::new((writer, events)));
        }
        Ok(())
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
