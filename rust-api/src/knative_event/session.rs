//! Session-worker payloads, distinct from the task-dispatch API payload.
use super::{Error, Event, identifier};
use crate::{
    json::{self, Object, Value},
    timestamp::{ProtoTimestamp, Timestamp},
};

pub struct SessionTask<'a> {
    pub session: &'a str,
    pub task: &'a str,
    pub tenant: &'a str,
    pub prompt: &'a str,
    pub agent: Option<&'a str>,
    /// Retains the legacy serialized model specification string.
    pub model: Option<&'a str>,
    pub metadata: &'a Object,
    pub notify_email: Option<&'a str>,
}

/// Status notification; a broker acknowledgement does not commit task state.
pub struct SessionStatus<'a> {
    pub session: &'a str,
    pub task: &'a str,
    pub tenant: &'a str,
    pub status: &'a str,
    pub result: Option<&'a str>,
    pub error: Option<&'a str>,
    pub worker: Option<&'a str>,
}

impl Event {
    /// Caller supplies identifiers from owned database records, not request metadata.
    pub fn session_task_created(
        id: &str,
        source: &str,
        task: &SessionTask<'_>,
        now: &Timestamp,
    ) -> Result<Self, Error> {
        if !identifier(task.task)
            || task.prompt.is_empty()
            || task.prompt.len() > 512 * 1024
            || task.prompt.contains('\0')
            || task.agent.is_some_and(|v| !identifier(v))
            || task
                .model
                .is_some_and(|v| v.is_empty() || v.len() > 16384 || v.chars().any(char::is_control))
            || task
                .notify_email
                .is_some_and(|v| crate::notifications::email::address(v).is_err())
            || json::encode(&Value::Object(task.metadata.clone())).len() > 256 * 1024
        {
            return Err(Error::Invalid);
        }
        let mut metadata = task.metadata.clone();
        metadata.insert("tenant_id".into(), Value::String(task.tenant.into()));
        let mut data = Object::from([
            ("task_id".into(), Value::String(task.task.into())),
            ("prompt".into(), Value::String(task.prompt.into())),
            ("agent".into(), optional(task.agent)),
            ("model".into(), optional(task.model)),
            ("metadata".into(), Value::Object(metadata)),
        ]);
        if let Some(email) = task.notify_email {
            data.insert("notify_email".into(), Value::String(email.into()));
        }
        let mut extensions = Object::from([("taskid".into(), Value::String(task.task.into()))]);
        if let Some(agent) = task.agent {
            extensions.insert("agent".into(), Value::String(agent.into()));
        }
        if let Some(model) = task.model {
            extensions.insert("model".into(), Value::String(model.into()));
        }
        session_event(
            id,
            source,
            task.session,
            task.tenant,
            "codetether.task.created",
            data,
            extensions,
            now,
        )
    }

    /// Encodes persisted status for publication after the owning transaction commits.
    pub fn session_task_updated(
        id: &str,
        source: &str,
        status: &SessionStatus<'_>,
        now: &Timestamp,
    ) -> Result<Self, Error> {
        if !identifier(status.task)
            || !matches!(
                status.status,
                "pending"
                    | "queued"
                    | "assigned"
                    | "running"
                    | "completed"
                    | "failed"
                    | "cancelled"
            )
            || status.worker.is_some_and(|v| !identifier(v))
            || [status.result, status.error]
                .into_iter()
                .flatten()
                .any(|v| v.len() > 512 * 1024 || v.contains('\0'))
        {
            return Err(Error::Invalid);
        }
        let data = Object::from([
            ("task_id".into(), Value::String(status.task.into())),
            ("status".into(), Value::String(status.status.into())),
            ("result".into(), optional(status.result)),
            ("error".into(), optional(status.error)),
            ("worker_id".into(), optional(status.worker)),
        ]);
        let mut extensions = Object::from([
            ("taskid".into(), Value::String(status.task.into())),
            ("taskstatus".into(), Value::String(status.status.into())),
        ]);
        if let Some(worker) = status.worker {
            extensions.insert("workerid".into(), Value::String(worker.into()));
        }
        session_event(
            id,
            source,
            status.session,
            status.tenant,
            "codetether.task.updated",
            data,
            extensions,
            now,
        )
    }

    /// Session termination remains a notification, not evidence that a worker stopped.
    pub fn session_ended(
        id: &str,
        source: &str,
        session: &str,
        tenant: &str,
        now: &Timestamp,
    ) -> Result<Self, Error> {
        session_event(
            id,
            source,
            session,
            tenant,
            "codetether.session.ended",
            Object::from([("reason".into(), Value::String("user_requested".into()))]),
            Object::new(),
            now,
        )
    }
}

fn optional(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |v| Value::String(v.into()))
}

#[allow(clippy::too_many_arguments)]
fn session_event(
    id: &str,
    source: &str,
    session: &str,
    tenant: &str,
    kind: &str,
    mut data: Object,
    mut envelope: Object,
    now: &Timestamp,
) -> Result<Event, Error> {
    // The source is an explicit URI reference. Reject whitespace/control bytes
    // and non-ASCII input instead of silently changing the configured identity.
    if ![id, session, tenant].iter().all(|v| identifier(v))
        || source.is_empty()
        || source.len() > 2048
        || !valid_source(source)
    {
        return Err(Error::Invalid);
    }
    data.insert("session_id".into(), Value::String(session.into()));
    data.insert("tenant_id".into(), Value::String(tenant.into()));
    for (key, value) in [
        ("id", id),
        ("source", source),
        ("type", kind),
        ("specversion", "1.0"),
        ("datacontenttype", "application/json"),
        ("session", session),
        ("tenant", tenant),
    ] {
        envelope.insert(key.into(), Value::String(value.into()));
    }
    envelope.insert(
        "time".into(),
        Value::String(
            ProtoTimestamp::from_stored(now)
                .map_err(|_| Error::Invalid)?
                .as_str()
                .into(),
        ),
    );
    envelope.insert("data".into(), Value::Object(data));
    let body = json::encode(&Value::Object(envelope));
    if body.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    Ok(Event {
        id: id.into(),
        body,
    })
}

fn valid_source(source: &str) -> bool {
    let mut bytes = source.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            if !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
            {
                return false;
            }
        } else if !byte.is_ascii_alphanumeric() && !b"-._~:/?#[]@!$&'()*+,;=".contains(&byte) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    fn now() -> Timestamp {
        Timestamp::from_value(&Value::String("2026-11-23T12:30:00+02:00".into())).unwrap()
    }
    #[test]
    fn session_payload_preserves_worker_fields_and_authenticated_scope() {
        let metadata = Object::from([
            ("tenant_id".into(), Value::String("forged".into())),
            (
                "codebase_path".into(),
                Value::String("/work/project".into()),
            ),
        ]);
        let task = SessionTask {
            session: "session-1",
            task: "task-1",
            tenant: "tenant-1",
            prompt: "Review",
            agent: Some("build"),
            model: Some(r#"{"provider":"local","model":"test"}"#),
            metadata: &metadata,
            notify_email: Some("user@example.com"),
        };
        let event = Event::session_task_created("event-1", "a2a-server", &task, &now()).unwrap();
        let Value::Object(value) = json::parse(event.body()).unwrap() else {
            panic!()
        };
        let Value::Object(data) = &value["data"] else {
            panic!()
        };
        assert_eq!(
            value["type"],
            Value::String("codetether.task.created".into())
        );
        assert_eq!(value["time"], Value::String("2026-11-23T10:30:00Z".into()));
        for (extension, field) in [
            ("session", "session_id"),
            ("taskid", "task_id"),
            ("tenant", "tenant_id"),
            ("agent", "agent"),
            ("model", "model"),
        ] {
            assert_eq!(value[extension], data[field]);
        }
        let Value::Object(stored_metadata) = &data["metadata"] else {
            panic!()
        };
        assert_eq!(
            stored_metadata["tenant_id"],
            Value::String("tenant-1".into())
        );
        assert_eq!(data["prompt"], Value::String("Review".into()));
        assert_eq!(
            data["notify_email"],
            Value::String("user@example.com".into())
        );
        assert_eq!(stored_metadata["codebase_path"], metadata["codebase_path"]);
    }
    #[test]
    fn rejects_oversized_or_invalid_payloads_and_preserves_absent_fields() {
        let metadata = Object::new();
        let mut task = SessionTask {
            session: "s",
            task: "t",
            tenant: "owner",
            prompt: "p",
            agent: None,
            model: None,
            metadata: &metadata,
            notify_email: None,
        };
        let event = Event::session_task_created("e", "a2a-server", &task, &now()).unwrap();
        let Value::Object(value) = json::parse(event.body()).unwrap() else {
            panic!()
        };
        let Value::Object(data) = &value["data"] else {
            panic!()
        };
        assert_eq!(data["agent"], Value::Null);
        assert_eq!(data["model"], Value::Null);
        assert!(!data.contains_key("notify_email"));
        assert!(!value.contains_key("agent"));
        assert!(!value.contains_key("model"));
        task.notify_email = Some("bad\r\nBcc: victim@example.com");
        assert!(matches!(
            Event::session_task_created("e", "a2a-server", &task, &now()),
            Err(Error::Invalid)
        ));
        task.notify_email = None;
        let large = "p".repeat(512 * 1024 + 1);
        task.prompt = &large;
        assert!(matches!(
            Event::session_task_created("e", "a2a-server", &task, &now()),
            Err(Error::Invalid)
        ));
        task.prompt = "p";
        for source in ["source%", "source%ZZ", "source\\path", "<source>"] {
            assert!(matches!(
                Event::session_task_created("e", source, &task, &now()),
                Err(Error::Invalid)
            ));
        }
    }
    #[test]
    fn status_contract_keeps_nulls_routing_and_bounded_payloads() {
        let mut status = SessionStatus {
            session: "s",
            task: "t",
            tenant: "owner",
            status: "completed",
            result: Some("Done.\nVerified."),
            error: None,
            worker: Some("w"),
        };
        let event = Event::session_task_updated("e", "a2a-server", &status, &now()).unwrap();
        let Value::Object(value) = json::parse(event.body()).unwrap() else {
            panic!()
        };
        let Value::Object(data) = &value["data"] else {
            panic!()
        };
        assert_eq!(
            value["type"],
            Value::String("codetether.task.updated".into())
        );
        for (extension, field) in [
            ("session", "session_id"),
            ("taskid", "task_id"),
            ("tenant", "tenant_id"),
            ("taskstatus", "status"),
            ("workerid", "worker_id"),
        ] {
            assert_eq!(value[extension], data[field]);
        }
        assert_eq!(data["result"], Value::String("Done.\nVerified.".into()));
        assert_eq!(data["error"], Value::Null);
        status.worker = None;
        let event = Event::session_task_updated("e", "a2a-server", &status, &now()).unwrap();
        let Value::Object(value) = json::parse(event.body()).unwrap() else {
            panic!()
        };
        let Value::Object(data) = &value["data"] else {
            panic!()
        };
        assert!(!value.contains_key("workerid"));
        assert_eq!(data["worker_id"], Value::Null);
        status.status = "invented";
        assert!(matches!(
            Event::session_task_updated("e", "a2a-server", &status, &now()),
            Err(Error::Invalid)
        ));
        status.status = "failed";
        let large = "x".repeat(512 * 1024 + 1);
        status.error = Some(&large);
        assert!(matches!(
            Event::session_task_updated("e", "a2a-server", &status, &now()),
            Err(Error::Invalid)
        ));
        let escaped = "\n".repeat(512 * 1024);
        status.error = Some(&escaped);
        assert!(matches!(
            Event::session_task_updated("e", "a2a-server", &status, &now()),
            Err(Error::Invalid)
        ));
    }

    #[test]
    fn ended_is_tenant_scoped_and_rejects_invalid_context() {
        let event =
            Event::session_ended("event", "a2a-server", "session", "tenant", &now()).unwrap();
        let Value::Object(value) = json::parse(event.body()).unwrap() else {
            panic!()
        };
        let Value::Object(data) = &value["data"] else {
            panic!()
        };
        assert_eq!(
            value["type"],
            Value::String("codetether.session.ended".into())
        );
        assert_eq!(data["reason"], Value::String("user_requested".into()));
        for (id, source, session, tenant) in [
            ("", "a2a-server", "s", "t"),
            ("e", "bad source", "s", "t"),
            ("e", "a2a-server", "", "t"),
            ("e", "a2a-server", "s", ""),
        ] {
            assert!(matches!(
                Event::session_ended(id, source, session, tenant, &now()),
                Err(Error::Invalid)
            ));
        }
    }
}
