//! Worker SSE replay protocol, ported from stream_epoch/emit/replay_ring.
use super::events::{Event, EventError};
use crate::json::{Object, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidEpoch,
    Limit,
    SequenceExhausted,
    Entropy,
    Event(EventError),
}
impl From<EventError> for Error {
    fn from(error: EventError) -> Self {
        Self::Event(error)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resume {
    Cold,
    ReplayAfter(u64),
    EpochMismatch,
    WindowExceeded,
}
pub fn is_sequenced(name: &str) -> bool {
    !matches!(
        name,
        "connected" | "heartbeat" | "task_available" | "resync-required"
    )
}
pub fn decide_resume(id: Option<&str>, epoch: &str, lowest: Option<u64>) -> Resume {
    let Some((old_epoch, sequence)) = id.and_then(|id| id.rsplit_once('.')) else {
        return Resume::Cold;
    };
    if old_epoch.is_empty() || sequence.is_empty() || !sequence.bytes().all(|b| b.is_ascii_digit())
    {
        return Resume::Cold;
    }
    let Ok(sequence) = sequence.parse::<u64>() else {
        return Resume::Cold;
    };
    if old_epoch != epoch {
        return Resume::EpochMismatch;
    }
    match lowest {
        Some(lowest) if sequence >= lowest.saturating_sub(1) => Resume::ReplayAfter(sequence),
        _ => Resume::WindowExceeded,
    }
}
/// All mutation requires exclusive access; callers share this behind a mutex.
pub struct Sequencer {
    epoch: String,
    next: u64,
    frames: VecDeque<(u64, Event)>,
    bytes: usize,
    max_events: usize,
    max_bytes: usize,
}
impl Sequencer {
    pub fn new(epoch: String, max_events: usize, max_bytes: usize) -> Result<Self, Error> {
        if epoch.is_empty()
            || epoch.len() > 256
            || !epoch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(Error::InvalidEpoch);
        }
        if max_events > 65536 || max_bytes > 64 * 1024 * 1024 {
            return Err(Error::Limit);
        }
        Ok(Self {
            epoch,
            next: 1,
            frames: VecDeque::new(),
            bytes: 0,
            max_events,
            max_bytes,
        })
    }
    pub fn epoch(&self) -> &str {
        &self.epoch
    }
    pub fn next_sequence(&self) -> u64 {
        self.next
    }
    pub fn retained_bytes(&self) -> usize {
        self.bytes
    }
    pub fn lowest_retained(&self) -> Option<u64> {
        self.frames.front().map(|(seq, _)| *seq)
    }
    pub fn emit(&mut self, name: &str, data: &Value) -> Result<Event, Error> {
        if !is_sequenced(name) {
            return Ok(Event::json(Some(name), None, data)?);
        }
        let next = self.next.checked_add(1).ok_or(Error::SequenceExhausted)?;
        let frame = Event::json(
            Some(name),
            Some(&format!("{}.{}", self.epoch, self.next)),
            data,
        )?;
        self.bytes += frame.as_bytes().len();
        self.frames.push_back((self.next, frame.clone()));
        self.next = next;
        while self.frames.len() > self.max_events || self.bytes > self.max_bytes {
            let (_, evicted) = self.frames.pop_front().expect("retained frame");
            self.bytes -= evicted.as_bytes().len();
        }
        Ok(frame)
    }
    /// Return the handshake prefix. The caller must subscribe to live events
    /// under the same lock to avoid a gap between snapshot and subscription.
    pub fn resume(&self, id: Option<&str>) -> Result<Vec<Event>, Error> {
        let reason = match decide_resume(id, &self.epoch, self.lowest_retained()) {
            Resume::Cold => return Ok(Vec::new()),
            Resume::ReplayAfter(sequence) => {
                return Ok(self
                    .frames
                    .iter()
                    .filter(|(seq, _)| *seq > sequence)
                    .map(|(_, frame)| frame.clone())
                    .collect());
            }
            Resume::EpochMismatch => "epoch_mismatch",
            Resume::WindowExceeded => "window_exceeded",
        };
        let data = Value::Object(Object::from([
            ("reason".into(), Value::String(reason.into())),
            ("head_seq".into(), Value::from(self.next - 1)),
            ("epoch".into(), Value::String(self.epoch.clone())),
        ]));
        Ok(vec![Event::json(Some("resync-required"), None, &data)?])
    }
}
/// State survives connections, not process restarts. Reaching the configured
/// worker bound rejects new registrations instead of silently evicting replay.
pub struct SequencerStore {
    workers: BTreeMap<String, Sequencer>,
    max_workers: usize,
}
impl SequencerStore {
    pub fn new(max_workers: usize) -> Result<Self, Error> {
        if max_workers == 0 || max_workers > 4096 {
            return Err(Error::Limit);
        }
        Ok(Self {
            workers: BTreeMap::new(),
            max_workers,
        })
    }
    pub fn get_or_create(&mut self, worker: &str) -> Result<&mut Sequencer, Error> {
        if worker.is_empty() || worker.len() > 512 {
            return Err(Error::Limit);
        }
        if !self.workers.contains_key(worker) {
            if self.workers.len() >= self.max_workers {
                return Err(Error::Limit);
            }
            self.workers.insert(
                worker.into(),
                Sequencer::new(
                    mint_epoch().map_err(|_| Error::Entropy)?,
                    1024,
                    4 * 1024 * 1024,
                )?,
            );
        }
        Ok(self.workers.get_mut(worker).expect("registered sequencer"))
    }
    pub fn remove(&mut self, worker: &str) {
        self.workers.remove(worker);
    }
}
/// Same 12 random hex characters as the Python epoch. Unix OS entropy only;
/// no clock/PID fallback that could reuse IDs after restart.
pub fn mint_epoch() -> io::Result<String> {
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut bytes = [0_u8; 6];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }
    #[cfg(not(unix))]
    {
        Err(io::ErrorKind::Unsupported.into())
    }
}
