//! Tenant-isolated replay/live handoff. Callers must authorize board access.
//!
//!     use codetether_api::http::board_streams::parse_cursor; assert_eq!(parse_cursor(Some(" 2 ")), Some(2));
pub mod ring;
use crate::{http::events::{Event, EventError, EventSender, EventStream}, json::Value};
use std::{collections::BTreeMap, sync::{Arc, Mutex, Weak}};
use ring::ReplayRing;
/// Resource exhaustion, poisoned state, or invalid SSE data.
///
///     use codetether_api::http::board_streams::Error; assert_eq!(Error::Limit, Error::Limit);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error { Limit, Unavailable, Event(EventError) }
type Key = (String, String);
struct Board { ring: ReplayRing, subscribers: BTreeMap<u64, EventSender>, last_seq: Option<u64> }
#[derive(Default)]
struct State { boards: BTreeMap<Key, Board>, next_id: u64 }
/// Shared bounded boards; dropping a stream immediately releases its subscriber slot.
///
///     use codetether_api::http::board_streams::BoardStreams; let _bus = BoardStreams::new(8, 4, 16).unwrap();
#[derive(Clone)]
pub struct BoardStreams { state: Arc<Mutex<State>>, max_boards: usize, max_subscribers: usize, queue_capacity: usize }
struct Subscription { state: Weak<Mutex<State>>, key: Key, id: u64 }
impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() && let Ok(mut state) = state.lock()
            && let Some(board) = state.boards.get_mut(&self.key) { board.subscribers.remove(&self.id); }
    }
}
impl BoardStreams {
    /// Limits: 1..=4096 boards, 1..=64 subscribers, 1..=1024 queued live frames.
    ///
    ///     use codetether_api::http::board_streams::BoardStreams; assert!(BoardStreams::new(1, 1, 0).is_err());
    pub fn new(max_boards: usize, max_subscribers_per_board: usize, queue_capacity: usize) -> Result<Self, Error> {
        if !(1..=4096).contains(&max_boards) || !(1..=64).contains(&max_subscribers_per_board)
            || !(1..=1024).contains(&queue_capacity) { return Err(Error::Limit); }
        Ok(Self { state: Arc::new(Mutex::new(State::default())), max_boards, max_subscribers: max_subscribers_per_board, queue_capacity })
    }
    fn board<'a>(&self, state: &'a mut State, key: &Key) -> Result<&'a mut Board, Error> {
        if !state.boards.contains_key(key) && state.boards.len() >= self.max_boards { return Err(Error::Limit); }
        Ok(state.boards.entry(key.clone()).or_insert_with(|| Board {
            ring: ReplayRing::new(1024, 4 * 1024 * 1024), subscribers: BTreeMap::new(), last_seq: None,
        }))
    }
    /// Retain then fan out; returns queued deliveries. Non-increasing sequences return `Limit`.
    ///
    ///     use codetether_api::{http::board_streams::BoardStreams, json::Value}; let b = BoardStreams::new(1, 1, 1).unwrap(); assert_eq!(b.publish("t", "b", 1, "change", &Value::Null), Ok(0));
    pub fn publish(&self, tenant_id: &str, board_id: &str, seq: u64, event_name: &str, payload: &Value) -> Result<usize, Error> {
        let event = Event::json(Some(event_name), Some(&seq.to_string()), payload).map_err(Error::Event)?;
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        let board = self.board(&mut state, &(tenant_id.into(), board_id.into()))?;
        if board.last_seq.is_some_and(|last| seq <= last) { return Err(Error::Limit); }
        board.last_seq = Some(seq); board.ring.push(seq, event.clone());
        board.subscribers.retain(|_, sender| sender.send(event.clone()).is_ok());
        Ok(board.subscribers.len())
    }
    /// Atomically snapshot replay and register live delivery; replay precedes the live queue.
    ///
    ///     use codetether_api::http::board_streams::BoardStreams; let b = BoardStreams::new(1, 1, 1).unwrap(); let _s = b.subscribe("t", "b", Some(0)).unwrap();
    pub fn subscribe(&self, tenant_id: &str, board_id: &str, last_event_id: Option<u64>) -> Result<EventStream, Error> {
        let key = (tenant_id.into(), board_id.into());
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        let id = state.next_id; state.next_id = id.checked_add(1).ok_or(Error::Limit)?;
        let board = self.board(&mut state, &key)?;
        if board.subscribers.len() >= self.max_subscribers { return Err(Error::Limit); }
        let prefix = last_event_id.map_or_else(Vec::new, |cursor| board.ring.after(cursor));
        let (sender, stream) = EventStream::channel(self.queue_capacity).map_err(Error::Event)?;
        let stream = stream.with_prefix(prefix).map_err(Error::Event)?;
        board.subscribers.insert(id, sender); drop(state);
        Ok(stream.with_guard(Subscription { state: Arc::downgrade(&self.state), key, id }))
    }
}
/// Parse trimmed unsigned decimal Last-Event-ID; malformed or overflowing values are absent.
///
///     use codetether_api::http::board_streams::parse_cursor; assert_eq!(parse_cursor(Some(" 42 ")), Some(42));
pub fn parse_cursor(raw: Option<&str>) -> Option<u64> {
    let value = raw?.trim(); if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) { return None; } value.parse().ok()
}
#[cfg(test)] mod tests;