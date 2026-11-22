//! Consume the existing task.updated broker channel as storage invalidations.
//! This is live pub/sub, not a durable outbox or authenticated event content.
use super::{Reconciliation, Repository, TaskService};
use crate::{
    broker::{Broker, EventSubscription},
    json::Value,
};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Broker(crate::broker::Error),
    InvalidNotification,
    Storage(super::Error),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    Idle,
    Missing,
    Refreshed,
}
pub struct TaskUpdates {
    subscription: EventSubscription,
}
impl TaskUpdates {
    /// Returns only once Redis confirms subscription. Subscribe before serving
    /// streams so notifications cannot fall into a startup registration gap.
    pub fn subscribe(broker: &Broker) -> Result<Self, Error> {
        Ok(Self {
            subscription: broker.subscribe("task.updated").map_err(Error::Broker)?,
        })
    }
    /// Recover a disconnected consumer. Establish live delivery before reading
    /// snapshots so concurrent notifications queue behind reconciliation.
    /// Returns no healthy subscription when any required storage read fails.
    pub fn subscribe_and_reconcile<R: Repository>(
        broker: &Broker,
        tasks: &TaskService<R>,
    ) -> Result<(Self, Reconciliation), Error> {
        let subscription = Self::subscribe(broker)?;
        let recovered = tasks.refresh_subscribers().map_err(Error::Storage)?;
        Ok((subscription, recovered))
    }
    /// Caller owns the receive loop, shutdown and reconnection policy. A Redis
    /// transport error must not be treated as an idle, healthy subscription.
    pub fn receive<R: Repository>(
        &mut self,
        tasks: &TaskService<R>,
        wait: Duration,
    ) -> Result<Received, Error> {
        let Some(event) = self.subscription.receive(wait).map_err(Error::Broker)? else {
            return Ok(Received::Idle);
        };
        let Value::Object(data) = event.data else {
            return Err(Error::InvalidNotification);
        };
        let Some(Value::String(id)) = data.get("task_id") else {
            return Err(Error::InvalidNotification);
        };
        if id.is_empty() || id.len() > 1024 || id.chars().any(char::is_control) {
            return Err(Error::InvalidNotification);
        }
        // Ignore status/final/agent/tenant claims. Redis channels cross database
        // boundaries, so only the selected repository supplies task state.
        Ok(if tasks.refresh(id).map_err(Error::Storage)? {
            Received::Refreshed
        } else {
            Received::Missing
        })
    }
    pub fn close(&mut self) {
        self.subscription.close();
    }
}
