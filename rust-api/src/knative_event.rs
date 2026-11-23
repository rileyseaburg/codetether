//! CloudEvents 1.0 structured JSON for Knative task and session contracts.
//! Caller persists the event and a send-attempt marker before invoking publish.
mod session;
pub use session::{SessionStatus, SessionTask};

use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    timestamp::{ProtoTimestamp, Timestamp},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    OutcomeUnknown,
}
pub struct Task<'a> {
    pub id: &'a str,
    pub tenant: &'a str,
    pub user: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub agent_type: &'a str,
    pub model: Option<&'a str>,
    pub priority: u32,
    pub timeout_seconds: u32,
    pub webhook: Option<&'a str>,
    pub metadata: &'a Object,
}
#[derive(Clone)]
pub struct Event {
    id: String,
    body: String,
}
fn identifier(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}
impl Event {
    pub fn task_created(id: &str, task: &Task<'_>, now: &Timestamp) -> Result<Self, Error> {
        if ![id, task.id, task.tenant, task.user, task.agent_type]
            .iter()
            .all(|s| identifier(s))
            || !(1..=200).contains(&task.title.chars().count())
            || task.title.contains('\0')
            || !(10..=100000).contains(&task.description.chars().count())
            || task.description.contains('\0')
            || task.model.is_some_and(|s| !identifier(s))
            || task.priority > 100
            || !(60..=604800).contains(&task.timeout_seconds)
            || task
                .webhook
                .is_some_and(|s| s.len() > 2048 || s.chars().any(char::is_control))
            || json::encode(&Value::Object(task.metadata.clone())).len() > 256 * 1024
        {
            return Err(Error::Invalid);
        }
        let now = ProtoTimestamp::from_stored(now)
            .map_err(|_| Error::Invalid)?
            .as_str()
            .to_owned();
        let mut metadata = task.metadata.clone();
        // Request metadata never determines the authenticated execution owner.
        for (key, value) in [
            ("tenant_id", Value::String(task.tenant.into())),
            ("user_id", Value::String(task.user.into())),
            (
                "webhook_url",
                task.webhook
                    .map_or(Value::Null, |s| Value::String(s.into())),
            ),
            (
                "task_timeout_seconds",
                Value::from(u64::from(task.timeout_seconds)),
            ),
        ] {
            metadata.insert(key.into(), value);
        }
        let data = Object::from([
            ("task_id".into(), Value::String(task.id.into())),
            ("title".into(), Value::String(task.title.into())),
            ("description".into(), Value::String(task.description.into())),
            ("agent_type".into(), Value::String(task.agent_type.into())),
            (
                "model".into(),
                task.model.map_or(Value::Null, |s| Value::String(s.into())),
            ),
            ("priority".into(), Value::from(u64::from(task.priority))),
            ("metadata".into(), Value::Object(metadata)),
            ("dispatched_at".into(), Value::String(now.clone())),
            (
                "task_timeout_seconds".into(),
                Value::from(u64::from(task.timeout_seconds)),
            ),
        ]);
        let body = json::encode(&Value::Object(Object::from([
            ("id".into(), Value::String(id.into())),
            (
                "source".into(),
                Value::String("codetether:a2a-server".into()),
            ),
            (
                "type".into(),
                Value::String("codetether.task.created".into()),
            ),
            ("specversion".into(), Value::String("1.0".into())),
            ("time".into(), Value::String(now)),
            (
                "datacontenttype".into(),
                Value::String("application/json".into()),
            ),
            ("data".into(), Value::Object(data)),
        ])));
        if body.len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            id: id.into(),
            body,
        })
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn body(&self) -> &str {
        &self.body
    }
    /// Acknowledges only broker HTTP acceptance, never successful task execution.
    /// Every unsuccessful send is uncertain; this function never falls back or retries.
    pub fn publish(
        &self,
        client: &LocalClient,
        path: &str,
        authorize: impl FnOnce() -> bool,
    ) -> Result<u16, Error> {
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.bytes().any(|b| b <= 32 || b >= 127 || b == b'#')
        {
            return Err(Error::Invalid);
        }
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = client
            .post_cloudevent(path, self.body.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if (200..300).contains(&response.status) {
            Ok(response.status)
        } else {
            Err(Error::OutcomeUnknown)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        time::Duration,
    };
    fn event() -> Event {
        let metadata = Object::from([
            ("tenant_id".into(), Value::String("forged".into())),
            ("user_id".into(), Value::String("forged".into())),
            ("source".into(), Value::String("github-actions".into())),
        ]);
        Event::task_created(
            "stable-event",
            &Task {
                id: "task-1",
                tenant: "tenant-1",
                user: "user-1",
                title: "Review",
                description: "Review this pull request",
                agent_type: "code-review",
                model: None,
                priority: 7,
                timeout_seconds: 3600,
                webhook: Some("https://hooks.example.invalid/result"),
                metadata: &metadata,
            },
            &Timestamp::from_value(&Value::String("2026-11-23T12:30:00+02:00".into())).unwrap(),
        )
        .unwrap()
    }
    #[test]
    fn rejects_invalid_bounds_and_missing_owner() {
        let metadata = Object::new();
        let now = Timestamp::now_naive_utc().unwrap();
        let mut task = Task {
            id: "task",
            tenant: "tenant",
            user: "user",
            title: "Title",
            description: "Long enough description",
            agent_type: "code-review",
            model: None,
            priority: 0,
            timeout_seconds: 600,
            webhook: None,
            metadata: &metadata,
        };
        task.tenant = "";
        assert!(matches!(
            Event::task_created("event", &task, &now),
            Err(Error::Invalid)
        ));
        task.tenant = "tenant";
        task.priority = 101;
        assert!(matches!(
            Event::task_created("event", &task, &now),
            Err(Error::Invalid)
        ));
        task.priority = 0;
        task.timeout_seconds = 604801;
        assert!(matches!(
            Event::task_created("event", &task, &now),
            Err(Error::Invalid)
        ));
        task.timeout_seconds = 600;
        task.model = Some("invalid\nmodel");
        assert!(matches!(
            Event::task_created("event", &task, &now),
            Err(Error::Invalid)
        ));
        task.model = None;
        let oversized = Object::from([("data".into(), Value::String("x".repeat(256 * 1024)))]);
        task.metadata = &oversized;
        assert!(matches!(
            Event::task_created("event", &task, &now),
            Err(Error::Invalid)
        ));
    }
    #[test]
    fn stable_event_has_rfc3339_time_and_authoritative_metadata() {
        let event = event();
        assert_eq!(event.id(), "stable-event");
        let Value::Object(v) = json::parse(event.body()).unwrap() else {
            panic!()
        };
        assert_eq!(v["specversion"], Value::String("1.0".into()));
        assert_eq!(v["time"], Value::String("2026-11-23T10:30:00Z".into()));
        let Value::Object(data) = &v["data"] else {
            panic!()
        };
        let Value::Object(metadata) = &data["metadata"] else {
            panic!()
        };
        assert_eq!(metadata["tenant_id"], Value::String("tenant-1".into()));
        assert_eq!(metadata["user_id"], Value::String("user-1".into()));
        assert_eq!(metadata["source"], Value::String("github-actions".into()));
        assert_eq!(metadata["task_timeout_seconds"], Value::from(3600_u64));
    }
    #[test]
    fn sends_structured_mode_with_gateway_identity_and_no_automatic_retries() {
        for status in [200, 202, 204, 302, 400, 429, 500] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
                .unwrap()
                .with_bearer("gateway-token")
                .unwrap();
            let event = event();
            let sent = event.body().to_owned();
            let server = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let request = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
                assert_eq!(request.target, "/tenant/task-broker");
                assert_eq!(
                    request.header_values("content-type").collect::<Vec<_>>(),
                    vec![b"application/cloudevents+json".as_slice()]
                );
                assert_eq!(
                    request.header_values("authorization").collect::<Vec<_>>(),
                    vec![b"Bearer gateway-token".as_slice()]
                );
                assert!(!request.headers.iter().any(|h| h.name.starts_with("ce-")));
                assert_eq!(request.body, sent.as_bytes());
                write!(
                    &stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                drop(stream);
                listener.set_nonblocking(true).unwrap();
                assert!(listener.accept().is_err());
            });
            assert_eq!(
                event.publish(&client, "/tenant/task-broker", || true),
                if status < 300 {
                    Ok(status)
                } else {
                    Err(Error::OutcomeUnknown)
                }
            );
            server.join().unwrap();
        }
    }
    #[test]
    fn denial_does_not_send_and_lost_acknowledgement_remains_unknown() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_millis(100)).unwrap();
        let event = event();
        assert_eq!(
            event.publish(&client, "/broker", || false),
            Err(Error::Forbidden)
        );
        assert_eq!(
            event.publish(&client, "//other/broker", || panic!("invalid target")),
            Err(Error::Invalid)
        );
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
        listener.set_nonblocking(false).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let request = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
            assert!(!request.body.is_empty());
        });
        assert_eq!(
            event.publish(&client, "/broker", || true),
            Err(Error::OutcomeUnknown)
        );
        server.join().unwrap();
    }
}
