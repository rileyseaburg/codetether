//! Ownership metadata and server-authenticated voice-agent telemetry.
use super::{Error, name, string};
use crate::json::{self, Object, Value};
pub struct Owner {
    user: String,
    tenant: Option<String>,
}
impl Owner {
    /// Inputs must be the verified principal, never the request's user_id.
    pub fn new(user: &str, tenant: Option<&str>) -> Result<Self, Error> {
        name(user)?;
        if let Some(tenant) = tenant {
            name(tenant)?;
        }
        Ok(Self {
            user: user.into(),
            tenant: tenant.map(str::to_owned),
        })
    }
    pub fn stamp(&self, metadata: &mut Object) {
        metadata.insert("user_id".into(), Value::String(self.user.clone()));
        metadata.insert(
            "tenant_id".into(),
            self.tenant
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        metadata.insert("ownership_version".into(), Value::from(1u64));
    }
    pub fn room_metadata(&self, room: &Object) -> Option<Object> {
        let metadata = match room.get("metadata")? {
            Value::String(s) => json::parse(s).ok()?,
            Value::Object(o) => Value::Object(o.clone()),
            _ => return None,
        };
        let Value::Object(metadata) = metadata else {
            return None;
        };
        let mut expected = Object::new();
        self.stamp(&mut expected);
        if expected.iter().all(|(k, v)| metadata.get(k) == Some(v)) {
            Some(metadata)
        } else {
            None
        }
    }
}
pub fn agent_state(participants: &[Object]) -> &str {
    let mut agents = participants.iter().filter(|p| match p.get("kind") {
        Some(Value::String(s)) => s == "AGENT",
        Some(Value::Number(n)) => n.as_str() == "4",
        _ => false,
    });
    let Some(agent) = agents.next() else {
        return "idle";
    };
    if agents.next().is_some() {
        return "unknown";
    }
    let Some(Value::Object(attrs)) = agent.get("attributes") else {
        return "unknown";
    };
    match string(attrs, "lk.agent.state") {
        Some(
            s @ ("idle" | "listening" | "thinking" | "speaking" | "tool_calling" | "tool_complete"
            | "error"),
        ) => s,
        _ => "unknown",
    }
}
