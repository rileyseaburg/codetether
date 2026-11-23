//! Demand-driven advisory notifications for durable persistent-worker work.
use super::{execution_claim::Error, usage::Config, worker_pending};
use crate::{
    conversations::worker_sync::WorkerIdentity, http::events::Event, json::Value,
    timestamp::Timestamp,
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub struct Discovery {
    pending: VecDeque<String>,
    next: Instant,
}
impl Default for Discovery {
    fn default() -> Self {
        Self::new()
    }
}
impl Discovery {
    pub fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            next: Instant::now(),
        }
    }
    pub fn poll(
        &mut self,
        config: &Config,
        worker: &WorkerIdentity,
        now: &Timestamp,
        tick: Instant,
    ) -> Result<Option<Event>, Error> {
        if self.pending.is_empty() {
            if tick < self.next {
                return Ok(None);
            }
            self.next = tick + Duration::from_secs(15);
            let Value::Object(mut page) = worker_pending::read(config, worker, now)? else {
                return Err(Error::Unavailable);
            };
            let Some(Value::Array(tasks)) = page.remove("tasks") else {
                return Err(Error::Unavailable);
            };
            for task in tasks {
                let Value::Object(task) = task else {
                    return Err(Error::Unavailable);
                };
                let Some(Value::String(id)) = task.get("id") else {
                    return Err(Error::Unavailable);
                };
                self.pending.push_back(id.clone());
            }
        }
        let Some(id) = self.pending.pop_front() else {
            return Ok(None);
        };
        // Store only IDs between writes. Re-read ownership, routing, lease,
        // persona and payload immediately before delivering this notification.
        let Some(task) = worker_pending::read_task(config, worker, now, &id)? else {
            return Ok(None);
        };
        Event::json(Some("task_available"), None, &task)
            .map(Some)
            .map_err(|_| Error::Unavailable)
    }
}
pub(super) fn enabled(capabilities: &[String]) -> bool {
    !capabilities.iter().any(|c| c == "knative")
        && capabilities.iter().any(|c| {
            matches!(
                c.as_str(),
                "persistent" | "persistent-workspace" | "persistent_workspace" | "harvester"
            )
        })
}
