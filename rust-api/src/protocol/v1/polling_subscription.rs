//! Demand-driven A2A events over committed execution snapshots.
use super::{Task, dispatch::Error, subscription};
use crate::{
    http::events::{Event, EventStream},
    json::Value,
};
use std::{
    collections::VecDeque,
    io,
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

pub fn open(
    id: &str,
    rpc_id: Value,
    load: impl Fn() -> Result<Task, Error> + Send + 'static,
    check: impl Fn() -> bool + Send + 'static,
) -> Result<EventStream, Error> {
    open_started(id, rpc_id, subscription::Start::Subscribe, load, check)
}

pub fn open_started(
    id: &str,
    rpc_id: Value,
    start: subscription::Start,
    load: impl Fn() -> Result<Task, Error> + Send + 'static,
    check: impl Fn() -> bool + Send + 'static,
) -> Result<EventStream, Error> {
    let (expected_context, history_length) = match &start {
        subscription::Start::Subscribe => (None, None),
        subscription::Start::Submitted {
            context_id,
            history_length,
        } => {
            if context_id.is_empty() || history_length.is_some_and(|n| n < 0) {
                return Err(Error::InvalidParams);
            }
            (Some(context_id.as_str()), *history_length)
        }
    };
    let mut first = load()?;
    if first.id != id || first.context_id.as_ref().is_none_or(String::is_empty) {
        return Err(Error::InvalidResponse);
    }
    if expected_context.is_some_and(|c| first.context_id.as_deref() != Some(c)) {
        return Err(Error::InvalidResponse);
    }
    if first.status.state.is_terminal() && start == subscription::Start::Subscribe {
        return Err(Error::UnsupportedOperation);
    }
    super::dispatch::limit_history(&mut first, history_length);
    let initial = subscription::snapshot(&rpc_id, &first).map_err(|_| Error::InvalidResponse)?;
    let (keepalive, stream) = EventStream::channel(1).map_err(|_| Error::Unavailable)?;
    let state = Mutex::new((first, VecDeque::<Event>::new(), Instant::now()));
    let stream = stream
        .with_guard(keepalive)
        .with_source(move || {
            let invalid = || io::Error::from(io::ErrorKind::InvalidData);
            let mut state = state.lock().map_err(|_| invalid())?;
            if let Some(event) = state.1.pop_front() {
                return Ok(Some(event));
            }
            if Instant::now() < state.2 {
                return Ok(None);
            }
            let mut current = load().map_err(|_| io::ErrorKind::PermissionDenied)?;
            if current.id != state.0.id || current.context_id != state.0.context_id {
                return Err(invalid());
            }
            super::dispatch::limit_history(&mut current, history_length);
            state.2 = Instant::now() + Duration::from_secs(1);
            if current == state.0 {
                return Ok(None);
            }
            let events = subscription::updates(&rpc_id, &current, &state.0.artifacts)
                .map_err(|_| invalid())?;
            if events.len() > 64 {
                return Err(invalid());
            }
            state.0 = current;
            state.1.extend(events);
            Ok(state.1.pop_front())
        })
        .with_delivery_check(check)
        .with_prefix(vec![initial])
        .map_err(|_| Error::Unavailable)?;
    stream
        .with_deadline(SystemTime::now() + Duration::from_secs(900))
        .map_err(|_| Error::Unavailable)
}
