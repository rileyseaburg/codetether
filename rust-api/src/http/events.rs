//! Bounded SSE delivery with explicit disconnect on subscriber overflow.
use crate::json::{self, Value};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant, SystemTime},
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
        Self::json_with_limit(name, id, value, 65536)
    }
    /// Encode a frame with an explicit bounded data budget.
    pub fn json_with_limit(
        name: Option<&str>,
        id: Option<&str>,
        value: &Value,
        limit: usize,
    ) -> Result<Self, EventError> {
        if limit == 0 || limit > 2 * 1024 * 1024 {
            return Err(EventError::TooLarge);
        }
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
        if data.len() > limit {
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
    source: Option<Box<dyn Fn() -> io::Result<Option<Event>> + Send>>,
    prefix: Vec<Event>,
    receiver: Receiver<Event>,
    overflow: Arc<AtomicBool>,
    // Holds a task subscription until transport completion/disconnect.
    guard: Option<Box<dyn Send>>,
    delivery_check: Option<Box<dyn Fn() -> bool + Send>>,
    deadline: Option<Box<(SystemTime, Instant)>>,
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
                source: None,
                prefix: Vec::new(),
                receiver,
                overflow,
                guard: None,
                delivery_check: None,
                deadline: None,
            },
        ))
    }
    /// Pull durable events only as the transport can write them. None waits
    /// for the next poll; an error closes the stream without a terminal event.
    pub fn with_source(
        mut self,
        source: impl Fn() -> io::Result<Option<Event>> + Send + 'static,
    ) -> Self {
        self.source = Some(Box::new(source));
        self
    }
    /// Bound a connection by both wall and monotonic time. Adding a later
    /// deadline cannot extend an existing one; clock rollback cannot extend it.
    pub fn with_deadline(mut self, expires_at: SystemTime) -> Result<Self, EventError> {
        let remaining = expires_at
            .duration_since(SystemTime::now())
            .map_err(|_| EventError::Closed)?;
        let monotonic = Instant::now()
            .checked_add(remaining)
            .ok_or(EventError::Closed)?;
        self.deadline = Some(Box::new(match self.deadline.as_deref() {
            Some(&(wall, instant)) => (wall.min(expires_at), instant.min(monotonic)),
            None => (expires_at, monotonic),
        }));
        Ok(self)
    }
    fn check_deadline(&self) -> io::Result<()> {
        if self
            .deadline
            .as_deref()
            .is_some_and(|&(wall, instant)| SystemTime::now() >= wall || Instant::now() >= instant)
        {
            Err(io::ErrorKind::PermissionDenied.into())
        } else {
            Ok(())
        }
    }
    pub fn with_guard(mut self, guard: impl Send + 'static) -> Self {
        self.guard = Some(Box::new((self.guard.take(), guard)));
        self
    }
    /// Recheck live access immediately before every frame, including replay
    /// and keep-alives. Failure closes the connection without queued payloads.
    /// Multiple checks compose so adding one cannot disable an earlier check.
    pub fn with_delivery_check(mut self, check: impl Fn() -> bool + Send + 'static) -> Self {
        let previous = self.delivery_check.take();
        self.delivery_check = Some(Box::new(move || {
            previous.as_ref().is_none_or(|check| check()) && check()
        }));
        self
    }
    fn check_delivery(&self) -> io::Result<()> {
        self.check_deadline()?;
        if self.delivery_check.as_ref().is_none_or(|check| check()) {
            self.check_deadline()
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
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
    /// Add a connection announcement without discarding replay frames.
    pub fn prepend_event(mut self, event: Event) -> Result<Self, EventError> {
        let mut prefix = std::mem::take(&mut self.prefix);
        prefix.insert(0, event);
        self.with_prefix(prefix)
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
            self.check_delivery()?;
            write(event.as_bytes())?;
            if event.1 {
                return Ok(());
            }
        }
        let mut last_write = Instant::now();
        loop {
            self.check_deadline()?;
            if shutdown.load(Ordering::Acquire) {
                return Ok(());
            }
            if self.overflow.load(Ordering::Acquire) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if let Some(source) = &self.source
                && let Some(event) = source()?
            {
                self.check_delivery()?;
                write(event.as_bytes())?;
                if event.1 {
                    return Ok(());
                }
                last_write = Instant::now();
                continue;
            }
            match self.receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => {
                    self.check_delivery()?;
                    write(event.as_bytes())?;
                    if event.1 {
                        return Ok(());
                    }
                    last_write = Instant::now();
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if last_write.elapsed() >= Duration::from_secs(15) {
                        self.check_delivery()?;
                        write(b": keep-alive\n\n")?;
                        last_write = Instant::now();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deadlines_cannot_be_extended_or_bypassed_by_wall_clock_rollback() {
        let (sender, stream) = EventStream::channel(1).unwrap();
        let first = SystemTime::now() + Duration::from_secs(60);
        let mut stream = stream.with_deadline(first).unwrap();
        let deadline = *stream.deadline.as_deref().unwrap();
        stream = stream
            .with_deadline(first + Duration::from_secs(60))
            .unwrap();
        assert_eq!(stream.deadline.as_deref(), Some(&deadline));
        // Simulate elapsed monotonic time while the wall clock is still earlier
        // than the credential's expiration. Neither replay nor live may pass.
        stream.deadline = Some(Box::new((first, Instant::now())));
        sender
            .send(Event::json(None, None, &Value::Null).unwrap())
            .unwrap();
        let stream = stream
            .prepend_event(Event::json(None, None, &Value::Null).unwrap())
            .unwrap();
        assert_eq!(
            stream
                .drive(&AtomicBool::new(false), |_| panic!("expired payload"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        let (_, stream) = EventStream::channel(1).unwrap();
        assert!(stream.with_deadline(SystemTime::UNIX_EPOCH).is_err());
    }
    #[test]
    fn expiration_during_access_lookup_prevents_frame_write() {
        let (_sender, stream) = EventStream::channel(1).unwrap();
        let stream = stream
            .prepend_event(Event::json(None, None, &Value::Null).unwrap())
            .unwrap()
            .with_deadline(SystemTime::now() + Duration::from_millis(10))
            .unwrap()
            .with_delivery_check(|| {
                std::thread::sleep(Duration::from_millis(20));
                true
            });
        assert_eq!(
            stream
                .drive(&AtomicBool::new(false), |_| panic!("expired during lookup"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn delivery_checks_cover_replay_and_cannot_be_replaced() {
        let (_sender, stream) = EventStream::channel(1).unwrap();
        let stream = stream
            .with_prefix(vec![Event::json(None, None, &Value::Null).unwrap()])
            .unwrap()
            .with_delivery_check(|| false)
            .with_delivery_check(|| true);
        let result = stream.drive(&AtomicBool::new(false), |_| {
            panic!("revoked replay was written")
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
    #[test]
    fn queued_frames_are_checked_again_after_access_revocation() {
        let (sender, stream) = EventStream::channel(2).unwrap();
        sender
            .send(Event::json(None, None, &Value::String("first".into())).unwrap())
            .unwrap();
        sender
            .send(
                Event::json(None, None, &Value::String("second".into()))
                    .unwrap()
                    .close_stream(),
            )
            .unwrap();
        let allowed = Arc::new(AtomicBool::new(true));
        let check = allowed.clone();
        let stream = stream.with_delivery_check(move || check.load(Ordering::Acquire));
        let mut output = Vec::new();
        let result = stream.drive(&AtomicBool::new(false), |bytes| {
            output.extend_from_slice(bytes);
            allowed.store(false, Ordering::Release);
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("first"));
        assert!(!output.contains("second"));
    }
}
