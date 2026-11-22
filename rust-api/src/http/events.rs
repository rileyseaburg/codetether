//! Bounded SSE delivery with explicit disconnect on subscriber overflow.
use crate::json::{self, Value};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventError {
    InvalidField,
    TooLarge,
    Closed,
    Overflow,
}
#[derive(Clone)]
pub struct Event(Vec<u8>, bool);
impl Event {
    pub fn json(name: Option<&str>, id: Option<&str>, value: &Value) -> Result<Self, EventError> {
        let mut frame = String::new();
        for (field, value, limit) in [("event", name, 128), ("id", id, 512)] {
            if let Some(value) = value {
                if value.len() > limit || value.chars().any(char::is_control) {
                    return Err(EventError::InvalidField);
                }
                frame.push_str(&format!("{field}: {value}\n"));
            }
        }
        let data = json::encode(value);
        if data.len() > 65536 {
            return Err(EventError::TooLarge);
        }
        frame.push_str("data: ");
        frame.push_str(&data);
        frame.push_str("\n\n");
        Ok(Self(frame.into_bytes(), false))
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
    /// End the stream after this event is successfully written.
    pub fn close_stream(mut self) -> Self {
        self.1 = true;
        self
    }
}
#[derive(Clone)]
pub struct EventSender {
    sender: SyncSender<Event>,
    overflow: Arc<AtomicBool>,
}
impl EventSender {
    /// Never block the task publisher on a slow network subscriber.
    pub fn send(&self, event: Event) -> Result<(), EventError> {
        if self.overflow.load(Ordering::Acquire) {
            return Err(EventError::Overflow);
        }
        match self.sender.try_send(event) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => {
                self.overflow.store(true, Ordering::Release);
                Err(EventError::Overflow)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => Err(EventError::Closed),
        }
    }
}
pub struct EventStream {
    prefix: Vec<Event>,
    receiver: Receiver<Event>,
    overflow: Arc<AtomicBool>,
    // Holds a task subscription until transport completion/disconnect.
    guard: Option<Box<dyn Send>>,
}
impl EventStream {
    pub fn channel(capacity: usize) -> Result<(EventSender, Self), EventError> {
        if !(1..=1024).contains(&capacity) {
            return Err(EventError::TooLarge);
        }
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let overflow = Arc::new(AtomicBool::new(false));
        Ok((
            EventSender {
                sender,
                overflow: overflow.clone(),
            },
            Self {
                prefix: Vec::new(),
                receiver,
                overflow,
                guard: None,
            },
        ))
    }
    pub fn with_guard(mut self, guard: impl Send + 'static) -> Self {
        self.guard = Some(Box::new((self.guard.take(), guard)));
        self
    }
    /// Replay is sent before the live queue, without consuming its capacity.
    pub fn with_prefix(mut self, prefix: Vec<Event>) -> Result<Self, EventError> {
        if prefix.len() > 1024 || prefix.iter().map(|e| e.0.len()).sum::<usize>() > 4 * 1024 * 1024
        {
            return Err(EventError::TooLarge);
        }
        self.prefix = prefix;
        Ok(self)
    }
    pub(super) fn drive(
        &self,
        shutdown: &AtomicBool,
        mut write: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        for event in &self.prefix {
            if shutdown.load(Ordering::Acquire) {
                return Ok(());
            }
            if self.overflow.load(Ordering::Acquire) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            write(event.as_bytes())?;
            if event.1 {
                return Ok(());
            }
        }
        let mut last_write = Instant::now();
        loop {
            if shutdown.load(Ordering::Acquire) {
                return Ok(());
            }
            if self.overflow.load(Ordering::Acquire) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            match self.receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => {
                    write(event.as_bytes())?;
                    if event.1 {
                        return Ok(());
                    }
                    last_write = Instant::now();
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if last_write.elapsed() >= Duration::from_secs(15) {
                        write(b": keep-alive\n\n")?;
                        last_write = Instant::now();
                    }
                }
            }
        }
    }
}
