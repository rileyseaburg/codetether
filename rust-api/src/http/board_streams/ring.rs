//! Bounded replay in insertion age, returned in sequence order.
//!
//!     use codetether_api::http::board_streams::ring::ReplayRing;
//!     assert!(ReplayRing::new(2, 4096).after(0).is_empty());
use crate::http::events::Event;
use std::collections::VecDeque;
/// Replay storage bounded by frame count and encoded SSE bytes.
///
///     use codetether_api::http::board_streams::ring::ReplayRing;
///     let _ring = ReplayRing::new(16, 65536);
pub struct ReplayRing {
    events: VecDeque<(u64, Event)>,
    bytes: usize,
    max_events: usize,
    max_bytes: usize,
}
impl ReplayRing {
    /// Construct an empty ring; either zero budget disables retention.
    ///
    ///     use codetether_api::http::board_streams::ring::ReplayRing;
    ///     assert!(ReplayRing::new(0, 0).after(0).is_empty());
    pub fn new(max_events: usize, max_bytes: usize) -> Self {
        Self { events: VecDeque::new(), bytes: 0, max_events, max_bytes }
    }
    /// Insert a frame, evicting oldest frames until both budgets hold.
    ///
    ///     use codetether_api::{http::{board_streams::ring::ReplayRing, events::Event}, json::Value};
    ///     let mut r = ReplayRing::new(1, 4096); r.push(1, Event::json(None, Some("1"), &Value::Null).unwrap());
    pub fn push(&mut self, seq: u64, event: Event) {
        self.bytes += event.as_bytes().len(); self.events.push_back((seq, event));
        while self.events.len() > self.max_events || self.bytes > self.max_bytes {
            if let Some((_, old)) = self.events.pop_front() { self.bytes -= old.as_bytes().len(); }
        }
    }
    /// Clone frames strictly after the cursor, sorted by sequence.
    ///
    ///     use codetether_api::http::board_streams::ring::ReplayRing;
    ///     assert!(ReplayRing::new(2, 4096).after(u64::MAX).is_empty());
    pub fn after(&self, cursor: u64) -> Vec<Event> {
        let mut frames: Vec<_> = self.events.iter().filter(|(seq, _)| *seq > cursor).collect();
        frames.sort_by_key(|(seq, _)| *seq); frames.into_iter().map(|(_, event)| event.clone()).collect()
    }
}