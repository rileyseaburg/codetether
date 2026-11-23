#![cfg(unix)]
#[path = "support/redis.rs"]
mod support;
use codetether_api::{
    broker::{Broker, Error, Subscribers},
    json::{self, Value},
    redis::{Client, Endpoint, Error as RedisError},
    task_state::TaskState,
    tasks::StatusEvent,
    timestamp::Timestamp,
};
use std::time::Duration;
const WAIT: Duration = Duration::from_secs(2);
fn now() -> Timestamp {
    Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap()
}
#[test]
fn publishes_legacy_envelope_to_global_and_specific_channels() {
    let redis = support::Redis::start(Some("synthetic-test-password"));
    let broker = Broker::new(redis.client());
    let mut all = broker.subscribe_all().unwrap();
    let mut specific = broker.subscribe("task.updated").unwrap();
    assert!(all.receive(Duration::from_millis(10)).unwrap().is_none());
    let event = StatusEvent {
        id: "task-1".into(),
        state: TaskState::Completed,
        final_event: true,
    };
    assert_eq!(
        broker
            .publish_task_update("worker-α", &event, &now())
            .unwrap(),
        Subscribers {
            global: 1,
            specific: 1
        }
    );
    let a = all.receive(WAIT).unwrap().unwrap();
    let b = specific.receive(WAIT).unwrap().unwrap();
    assert_eq!(a.kind, "task.updated");
    assert_eq!(a.timestamp, "2026-11-22T12:00:00");
    assert_eq!(a.data, b.data);
    assert_eq!(a.data, json::parse(r#"{"agent_name":"worker-α","task_id":"task-1","status":"completed","final":true,"timestamp":""}"#).unwrap());
    let bad = Client::new(Endpoint::Unix(redis.directory.join("redis.sock")))
        .unwrap()
        .credentials(None, "wrong".into());
    assert!(matches!(
        bad.subscribe("events"),
        Err(RedisError::Authentication)
    ));
}
#[test]
fn rejects_bad_envelopes_without_losing_next_framed_message() {
    let redis = support::Redis::start(None);
    let broker = Broker::new(redis.client());
    let mut subscriber = broker.subscribe("task.updated").unwrap();
    for bad in [
        "not-json",
        r#"{"type":"wrong","data":{},"timestamp":"now"}"#,
        r#"{"type":"task.updated","data":{}}"#,
    ] {
        redis
            .client()
            .command(&[b"PUBLISH", b"events:task.updated", bad.as_bytes()])
            .unwrap();
        assert!(matches!(subscriber.receive(WAIT), Err(Error::InvalidEvent)));
    }
    redis.client().command(&[b"PUBLISH", b"events:task.updated", br#"{"type":"task.updated","data":{"task_id":"old-python"},"timestamp":"2026-11-22T12:00:00"}"#]).unwrap();
    assert_eq!(
        subscriber.receive(WAIT).unwrap().unwrap().data,
        json::parse(r#"{"task_id":"old-python"}"#).unwrap()
    );
    subscriber.close();
    assert!(matches!(
        subscriber.receive(WAIT),
        Err(Error::Redis(RedisError::Unavailable))
    ));
}
#[test]
fn pubsub_is_global_across_databases_and_disconnect_requires_new_subscription() {
    let mut redis = support::Redis::start(None);
    let mut subscriber = redis.client().database(1).subscribe("events").unwrap();
    redis
        .client()
        .database(2)
        .command(&[b"PUBLISH", b"events", b"before restart"])
        .unwrap();
    assert_eq!(
        subscriber.receive(WAIT).unwrap(),
        Some(b"before restart".to_vec())
    );
    redis.restart();
    assert!(subscriber.receive(WAIT).is_err());
    assert!(matches!(
        subscriber.receive(WAIT),
        Err(RedisError::Unavailable)
    ));
    let mut replacement = redis.client().subscribe("events").unwrap();
    redis
        .client()
        .command(&[b"PUBLISH", b"events", b"after restart"])
        .unwrap();
    assert_eq!(
        replacement.receive(WAIT).unwrap(),
        Some(b"after restart".to_vec())
    );
}

#[test]
fn message_and_status_publications_match_python_broker_calls() {
    use codetether_api::protocol::models::{Message, TaskStatusInfo, WireModel};
    let redis = support::Redis::start(None);
    let broker = Broker::new(redis.client());
    let mut all = broker.subscribe_all().unwrap();
    let mut messages = broker.subscribe("message.sent").unwrap();
    let mut statuses = broker.subscribe("task.updated").unwrap();
    let Value::Array(cases) = json::parse(include_str!("fixtures/broker_events.json")).unwrap()
    else {
        panic!()
    };
    assert_eq!(cases.len(), 60);
    for (index, case) in cases.into_iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let Value::String(kind) = &case["kind"] else {
            panic!()
        };
        let counts = if kind == "message.sent" {
            let message = Message::from_value(&case["input"]).unwrap();
            broker
                .publish_message("sender:α", "recipient:β", &message, &now())
                .unwrap()
        } else {
            let Value::Object(input) = &case["input"] else {
                panic!()
            };
            let status = TaskStatusInfo::from_value(&input["status"]).unwrap();
            broker
                .publish_status_update(
                    "sender:α",
                    "task-fixture",
                    &status,
                    input["final"] == Value::Bool(true),
                    &now(),
                )
                .unwrap()
        };
        assert_eq!(
            counts,
            Subscribers {
                global: 1,
                specific: 1
            }
        );
        let event = all.receive(WAIT).unwrap().unwrap();
        assert_eq!(&event.kind, kind);
        assert_eq!(event.timestamp, now().isoformat());
        assert_eq!(event.data, case["data"], "case {index}");
        let specific = if kind == "message.sent" {
            &mut messages
        } else {
            &mut statuses
        };
        assert_eq!(specific.receive(WAIT).unwrap().unwrap().data, event.data);
    }
}

#[test]
fn task_notifications_reload_storage_instead_of_trusting_event_claims() {
    use codetether_api::tasks::{RedisTaskStore, TaskService, updates::{TaskUpdates, Received, Error as UpdateError}};
    use std::sync::{Arc, Mutex};
    let redis = support::Redis::start(None);
    let broker = Broker::new(redis.client());
    let reader = TaskService::new(RedisTaskStore::new(redis.client()));
    let writer = TaskService::new(RedisTaskStore::new(redis.client()));
    writer.create("shared".into(), None, None, &now()).unwrap();
    let received = Arc::new(Mutex::new(Vec::new()));
    let events = received.clone();
    let _guard = reader.subscribe("shared".into(), move |event| events.lock().unwrap().push(event.clone())).unwrap();
    let mut updates = TaskUpdates::subscribe(&broker).unwrap();
    assert_eq!(updates.receive(&reader, Duration::from_millis(10)).unwrap(), Received::Idle);
    // A forged completion notification cannot alter the stored pending task.
    broker.publish_task_update("untrusted", &StatusEvent { id: "shared".into(), state: TaskState::Completed, final_event: true }, &now()).unwrap();
    assert_eq!(updates.receive(&reader, WAIT).unwrap(), Received::Refreshed);
    assert_eq!(received.lock().unwrap()[0].state, TaskState::Submitted);
    assert!(!received.lock().unwrap()[0].final_event);
    writer.cancel("shared", &now()).unwrap();
    assert_eq!(received.lock().unwrap().len(), 1, "separate services share no process-local callbacks");
    broker.publish_task_update("worker", &StatusEvent { id: "shared".into(), state: TaskState::Submitted, final_event: false }, &now()).unwrap();
    assert_eq!(updates.receive(&reader, WAIT).unwrap(), Received::Refreshed);
    assert_eq!(received.lock().unwrap()[1].state, TaskState::Cancelled);
    assert!(received.lock().unwrap()[1].final_event);
    for payload in [r#"{}"#, r#"{"task_id":false}"#, r#"{"task_id":""}"#] {
        broker.publish("task.updated", json::parse(payload).unwrap(), &now()).unwrap();
        assert_eq!(updates.receive(&reader, WAIT), Err(UpdateError::InvalidNotification));
    }
    broker.publish("task.updated", json::parse(r#"{"task_id":"missing"}"#).unwrap(), &now()).unwrap();
    assert_eq!(updates.receive(&reader, WAIT).unwrap(), Received::Missing);
    assert_eq!(received.lock().unwrap().len(), 2);
    updates.close();
    assert!(matches!(updates.receive(&reader, WAIT), Err(UpdateError::Broker(_))));
}

#[test]
fn reconnect_recovers_active_tasks_before_draining_concurrent_notifications() {
    use codetether_api::tasks::{RedisTaskStore, TaskService, Reconciliation, updates::{TaskUpdates, Received}};
    use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};
    let redis = support::Redis::start(None);
    let broker = Arc::new(Broker::new(redis.client()));
    let writer = TaskService::new(RedisTaskStore::new(redis.client()));
    let reader = TaskService::new(RedisTaskStore::new(redis.client()));
    writer.create("watched".into(), None, None, &now()).unwrap();
    writer.create("unwatched".into(), None, None, &now()).unwrap();
    // An unrelated corrupt record must not block active-stream recovery.
    redis.client().command(&[b"HSET", b"task:unwatched", b"status", b"invalid-state"]).unwrap();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let notifications = Arc::new(AtomicUsize::new(0));
    let published_to = Arc::new(AtomicUsize::new(0));
    let mut guards = Vec::new();
    for listener in 0..2 {
        let events = observed.clone();
        let publisher = broker.clone();
        let calls = notifications.clone();
        let subscribers = published_to.clone();
        guards.push(reader.subscribe("watched".into(), move |event| {
            events.lock().unwrap().push(event.clone());
            if listener == 0 && calls.fetch_add(1, Ordering::SeqCst) == 0 {
                // Published during snapshot reconciliation: the new consumer
                // must already be subscribed and retain this notification.
                let delivery = publisher.publish_task_update("worker", event, &now()).unwrap();
                subscribers.store(delivery.specific as usize, Ordering::SeqCst);
            }
        }).unwrap());
    }
    let missing_calls = Arc::new(AtomicUsize::new(0));
    let missing_observer = missing_calls.clone();
    guards.push(reader.subscribe("missing".into(), move |_| { missing_observer.fetch_add(1, Ordering::SeqCst); }).unwrap());
    let mut disconnected = TaskUpdates::subscribe(&broker).unwrap();
    disconnected.close();
    writer.cancel("watched", &now()).unwrap();
    broker.publish_task_update("worker", &StatusEvent { id: "watched".into(), state: TaskState::Cancelled, final_event: true }, &now()).unwrap();
    assert!(observed.lock().unwrap().is_empty());
    let (mut updates, result) = TaskUpdates::subscribe_and_reconcile(&broker, &reader).unwrap();
    assert_eq!(result, Reconciliation { refreshed: 1, missing: 1 });
    assert_eq!(missing_calls.load(Ordering::SeqCst), 0);
    assert_eq!(published_to.load(Ordering::SeqCst), 1);
    assert_eq!(observed.lock().unwrap().len(), 2, "each listener is notified once per unique task read");
    assert!(observed.lock().unwrap().iter().all(|event| event.state == TaskState::Cancelled && event.final_event));
    assert_eq!(updates.receive(&reader, WAIT).unwrap(), Received::Refreshed);
    assert_eq!(observed.lock().unwrap().len(), 4);
    drop(guards);
    assert_eq!(reader.refresh_subscribers().unwrap(), Reconciliation::default());
    let _bad = reader.subscribe("unwatched".into(), |_| {}).unwrap();
    assert!(matches!(TaskUpdates::subscribe_and_reconcile(&broker, &reader),
        Err(codetether_api::tasks::updates::Error::Storage(_))));
}

#[test]
fn tenant_channels_isolate_publications_and_share_registry_lifecycle() {
    use codetether_api::registry::Registry;
    let redis = support::Redis::start(None);
    let tenant = "team:α";
    let broker = Broker::for_tenant(redis.client(), tenant).unwrap();
    let other = Broker::for_tenant(redis.client(), "team:α:").unwrap();
    let legacy = Broker::new(redis.client());
    let registry = Registry::for_tenant(redis.client(), tenant).unwrap();
    assert_eq!(broker.event_channel(), registry.event_channel());
    let mut all = broker.subscribe_all().unwrap();
    let mut specific = broker.subscribe("message.sent").unwrap();
    let mut foreign = other.subscribe_all().unwrap();
    let mut global = legacy.subscribe_all().unwrap();
    // Redis database selection cannot supply tenant isolation: channels do.
    let same = Broker::for_tenant(redis.client().database(2), tenant).unwrap();
    assert_eq!(
        same.publish("message.sent", Value::String("private".into()), &now()).unwrap(),
        Subscribers { global: 1, specific: 1 }
    );
    assert_eq!(all.receive(WAIT).unwrap().unwrap().data, Value::String("private".into()));
    assert_eq!(specific.receive(WAIT).unwrap().unwrap().data, Value::String("private".into()));
    let short = Duration::from_millis(50);
    assert!(foreign.receive(short).unwrap().is_none());
    assert!(global.receive(short).unwrap().is_none());

    registry.register(&json::parse(r#"{"name":"test-agent"}"#).unwrap(), None, None, &[], &now()).unwrap();
    assert_eq!(all.receive(WAIT).unwrap().unwrap().kind, "agent.registered");
    registry.unregister("test-agent", &now()).unwrap();
    assert_eq!(all.receive(WAIT).unwrap().unwrap().kind, "agent.unregistered");
    assert!(foreign.receive(short).unwrap().is_none());
    assert!(global.receive(short).unwrap().is_none());

    other.publish("message.sent", Value::Null, &now()).unwrap();
    assert_eq!(foreign.receive(WAIT).unwrap().unwrap().kind, "message.sent");
    legacy.publish("message.sent", Value::Null, &now()).unwrap();
    assert_eq!(global.receive(WAIT).unwrap().unwrap().kind, "message.sent");
    assert!(all.receive(short).unwrap().is_none());
    assert!(specific.receive(short).unwrap().is_none());
    for invalid in ["", " ", "bad\n", &"x".repeat(513)] {
        assert!(matches!(Broker::for_tenant(redis.client(), invalid), Err(Error::InvalidEvent)));
    }
    assert!(matches!(broker.publish("", Value::Null, &now()), Err(Error::InvalidEvent)));
}
