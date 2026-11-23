//! Redis event channels compatible with message_broker.py. Delivery is live
//! pub/sub, not durable messaging or authentication of publisher identity.
use crate::{
    json::{self, Object, Value},
    protocol::models::{Message, TaskStatusInfo},
    redis::{Client, Reply, Subscription},
    tasks::StatusEvent,
    timestamp::Timestamp,
};
use std::time::Duration;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Redis(crate::redis::Error),
    InvalidEvent,
}
impl From<crate::redis::Error> for Error {
    fn from(error: crate::redis::Error) -> Self {
        Self::Redis(error)
    }
}
pub struct BrokerEvent {
    pub kind: String,
    pub data: Value,
    pub timestamp: String,
}
pub struct Broker {
    client: Client,
    namespace: String,
}
pub struct EventSubscription {
    subscription: Subscription,
    expected: Option<String>,
}
/// Counts connected subscribers, not delivery acknowledgements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subscribers {
    /// Listeners on this broker scope's all-events channel (tenant or legacy).
    pub global: i64,
    pub specific: i64,
}
impl Broker {
    /// Legacy global channels. Tenant services must use for_tenant instead.
    pub fn new(client: Client) -> Self {
        Self {
            client,
            namespace: String::new(),
        }
    }
    /// The caller must derive tenant from verified identity or a trusted committed
    /// receipt. A namespace isolates routing; it does not authenticate publishers.
    pub fn for_tenant(client: Client, tenant: &str) -> Result<Self, Error> {
        if tenant.trim().is_empty() || tenant.len() > 512 || tenant.chars().any(char::is_control) {
            return Err(Error::InvalidEvent);
        }
        let encoded: String = tenant
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(Self {
            client,
            namespace: format!("codetether:tenant:{encoded}:"),
        })
    }
    pub fn event_channel(&self) -> String {
        format!("{}events", self.namespace)
    }
    fn channel(&self, kind: &str) -> Result<String, Error> {
        Ok(format!("{}{}", self.namespace, channel(kind)?))
    }
    pub fn publish(&self, kind: &str, data: Value, now: &Timestamp) -> Result<Subscribers, Error> {
        let channel = self.channel(kind)?;
        let payload = json::encode(&Value::Object(Object::from([
            ("type".into(), Value::String(kind.into())),
            ("data".into(), data),
            ("timestamp".into(), Value::String(now.isoformat())),
        ])));
        if payload.len() > 1024 * 1024 {
            return Err(Error::InvalidEvent);
        }
        let reply = self.client.command(&[b"EVAL", b"return {redis.call('PUBLISH', KEYS[1], ARGV[1]), redis.call('PUBLISH', KEYS[2], ARGV[1])}", b"2", self.event_channel().as_bytes(), channel.as_bytes(), payload.as_bytes()])?;
        match reply {
            Reply::Array(Some(values)) if values.len() == 2 => match (&values[0], &values[1]) {
                (Reply::Integer(global), Reply::Integer(specific))
                    if *global >= 0 && *specific >= 0 =>
                {
                    Ok(Subscribers {
                        global: *global,
                        specific: *specific,
                    })
                }
                _ => Err(Error::InvalidEvent),
            },
            _ => Err(Error::InvalidEvent),
        }
    }
    pub fn publish_task_update(
        &self,
        agent: &str,
        event: &StatusEvent,
        now: &Timestamp,
    ) -> Result<Subscribers, Error> {
        self.publish_status_update(
            agent,
            &event.id,
            &TaskStatusInfo {
                state: event.state,
                message: None,
                timestamp: None,
            },
            event.final_event,
            now,
        )
    }
    /// Preserve the status timestamp independently from the publication clock.
    pub fn publish_status_update(
        &self,
        agent: &str,
        id: &str,
        status: &TaskStatusInfo,
        final_event: bool,
        now: &Timestamp,
    ) -> Result<Subscribers, Error> {
        self.publish(
            "task.updated",
            Value::Object(Object::from([
                ("agent_name".into(), Value::String(agent.into())),
                ("task_id".into(), Value::String(id.into())),
                ("status".into(), Value::String(status.state.as_str().into())),
                ("final".into(), Value::Bool(final_event)),
                (
                    "timestamp".into(),
                    Value::String(status.timestamp.clone().unwrap_or_default()),
                ),
            ])),
            now,
        )
    }
    /// Publish the legacy inter-agent envelope. Routing names are metadata;
    /// authorization and recipient delivery acknowledgements belong to callers.
    pub fn publish_message(
        &self,
        from_agent: &str,
        to_agent: &str,
        message: &Message,
        now: &Timestamp,
    ) -> Result<Subscribers, Error> {
        self.publish(
            "message.sent",
            Value::Object(Object::from([
                ("from_agent".into(), Value::String(from_agent.into())),
                ("to_agent".into(), Value::String(to_agent.into())),
                ("message".into(), message.stored_value()),
                ("timestamp".into(), Value::String(now.isoformat())),
            ])),
            now,
        )
    }
    pub fn subscribe(&self, kind: &str) -> Result<EventSubscription, Error> {
        Ok(EventSubscription {
            subscription: self.client.subscribe(&self.channel(kind)?)?,
            expected: Some(kind.into()),
        })
    }
    pub fn subscribe_all(&self) -> Result<EventSubscription, Error> {
        Ok(EventSubscription {
            subscription: self.client.subscribe(&self.event_channel())?,
            expected: None,
        })
    }
}
impl EventSubscription {
    pub fn receive(&mut self, wait: Duration) -> Result<Option<BrokerEvent>, Error> {
        let Some(bytes) = self.subscription.receive(wait)? else {
            return Ok(None);
        };
        let Value::Object(mut value) =
            json::parse(std::str::from_utf8(&bytes).map_err(|_| Error::InvalidEvent)?)
                .map_err(|_| Error::InvalidEvent)?
        else {
            return Err(Error::InvalidEvent);
        };
        let Some(Value::String(kind)) = value.remove("type") else {
            return Err(Error::InvalidEvent);
        };
        if self
            .expected
            .as_ref()
            .is_some_and(|expected| *expected != kind)
        {
            return Err(Error::InvalidEvent);
        }
        let Some(Value::String(timestamp)) = value.remove("timestamp") else {
            return Err(Error::InvalidEvent);
        };
        let data = value.remove("data").ok_or(Error::InvalidEvent)?;
        Ok(Some(BrokerEvent {
            kind,
            data,
            timestamp,
        }))
    }
    pub fn close(&mut self) {
        self.subscription.close();
    }
}
fn channel(kind: &str) -> Result<String, Error> {
    if kind.is_empty() || kind.len() > 512 || kind.chars().any(char::is_control) {
        return Err(Error::InvalidEvent);
    }
    Ok(format!("events:{kind}"))
}
