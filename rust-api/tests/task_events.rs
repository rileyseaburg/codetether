#![cfg(unix)]
#[path = "support/redis.rs"]
#[allow(dead_code)] // This fixture also offers restart tests used by other suites.
mod support;
use codetether_api::{
    http::{
        self, Outgoing, ServerConfig,
        events::{Event, EventStream},
    },
    json::Value,
    tasks::{RedisTaskStore, TaskService},
    timestamp::Timestamp,
};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
#[test]
fn durable_cancellation_reaches_a_live_stream_and_releases_subscription() {
    let redis = support::Redis::start(None);
    let tasks = TaskService::new(RedisTaskStore::new(redis.client()));
    let now = Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap();
    tasks.create("events".into(), None, None, &now).unwrap();
    let (sender, stream) = EventStream::channel(8).unwrap();
    let sender_probe = sender.clone();
    let subscription = tasks
        .subscribe("events".into(), move |event| {
            let frame = Event::json(None, None, &event.to_value()).unwrap();
            let frame = if event.final_event {
                frame.close_stream()
            } else {
                frame
            };
            let _ = sender.send(frame);
        })
        .unwrap();
    let pending = Mutex::new(Some(stream.with_guard(subscription)));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let thread = std::thread::spawn(move || {
        http::serve(listener, ServerConfig::default(), shutdown, move |_| {
            Outgoing::Events(pending.lock().unwrap().take().unwrap())
        })
        .unwrap()
    });
    let mut socket = TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
        .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    tasks.cancel("events", &now).unwrap().unwrap();
    let mut output = String::new();
    socket.read_to_string(&mut output).unwrap();
    assert!(output.contains("\"state\":\"cancelled\""));
    assert!(output.contains("\"final\":true"));
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
    assert!(
        sender_probe
            .send(Event::json(None, None, &Value::Null).unwrap())
            .is_err()
    );
    assert_eq!(
        tasks.get("events").unwrap().unwrap().status.as_str(),
        "cancelled"
    );
}

#[test]
fn current_a2a_stream_sends_snapshot_and_closes_on_terminal_or_revoked_access() {
    use codetether_api::{
        json,
        protocol::{
            models::Task,
            rpc::tasks::{AccessError, TaskAccess},
            v1::{dispatch::Error, subscription},
        },
        tasks::Repository,
    };
    struct Access(AtomicBool);
    impl TaskAccess for Access {
        fn check(&self, permission: &str, _: &str) -> Result<(), AccessError> {
            assert_eq!(permission, "tasks:read");
            if self.0.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(AccessError::Forbidden)
            }
        }
    }
    for mode in ["allowed", "revoke-before-queue", "revoke-before-delivery", "delete"] {
        let revoke = mode == "revoke-before-queue";
        let redis = support::Redis::start(None);
        let store = RedisTaskStore::new(redis.client());
        let now = Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap();
        let task = Task::from_value_at(
            &json::parse(r#"{"id":"current","contextId":"conversation","status":"pending"}"#)
                .unwrap(),
            &now,
        )
        .unwrap();
        store.insert(&task).unwrap();
        let tasks = Arc::new(TaskService::new(store));
        let access = Arc::new(Access(AtomicBool::new(false)));
        assert!(matches!(
            subscription::subscribe(tasks.clone(), access.clone(), "current", Value::from(1_i64)),
            Err(Error::Forbidden)
        ));
        access.0.store(true, Ordering::Release);
        let stream =
            subscription::subscribe(tasks.clone(), access.clone(), "current", Value::from(1_i64))
                .unwrap();
        if revoke {
            access.0.store(false, Ordering::Release);
        }
        // Emulate an executor's committed output before its final status event.
        redis.client().command(&[
            b"HSET", b"task:current", b"artifacts",
            br#"[{"artifactId":"result","parts":[{"text":"executor output"}]}]"#,
        ]).unwrap();
        if mode == "delete" {
            assert!(tasks.delete("current").unwrap());
        } else {
            tasks.cancel("current", &now).unwrap();
        }
        access.0.store(true, Ordering::Release);
        let result = subscription::subscribe(tasks.clone(), access.clone(), "current", Value::from(1_i64));
        if mode == "delete" {
            assert!(matches!(result, Err(Error::NotFound)));
        } else {
            assert!(matches!(result, Err(Error::UnsupportedOperation)));
        }
        if mode == "revoke-before-delivery" {
            access.0.store(false, Ordering::Release);
        }
        let pending = Mutex::new(Some(stream));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let thread = std::thread::spawn(move || {
            http::serve(listener, ServerConfig::default(), shutdown, move |_| {
                Outgoing::Events(pending.lock().unwrap().take().unwrap())
            })
            .unwrap()
        });
        let mut socket = TcpStream::connect(addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .write_all(
                b"POST /a2a/jsonrpc HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
            )
            .unwrap();
        let mut output = String::new();
        socket.read_to_string(&mut output).unwrap();
        if mode == "revoke-before-delivery" {
            assert!(!output.contains("data: "));
            assert!(!output.contains("executor output"));
        } else if revoke || mode == "delete" {
            assert!(output.contains("TASK_STATE_SUBMITTED"));
            assert_eq!(output.matches("\"task\":").count(), 1);
            assert!(output.contains("Task stream unavailable"));
            assert!(!output.contains("TASK_STATE_CANCELED"));
            assert!(!output.contains("executor output"));
        } else {
            assert!(output.contains("TASK_STATE_SUBMITTED"));
            assert!(output.contains("\"contextId\":\"conversation\""));
            assert!(output.contains("\"jsonrpc\":\"2.0\""));
            assert_eq!(output.matches("\"task\":").count(), 1);
            assert!(output.contains("TASK_STATE_CANCELED"));
            assert_eq!(output.matches("\"statusUpdate\":").count(), 1);
            assert_eq!(output.matches("\"artifactUpdate\":").count(), 1);
            assert!(output.find("executor output").unwrap() < output.find("TASK_STATE_CANCELED").unwrap());
        }
        stop.store(true, Ordering::Release);
        thread.join().unwrap();
        assert_eq!(
            Arc::strong_count(&tasks),
            1,
            "subscription must not retain task service through a cycle"
        );
    }
}

#[test]
fn subscribe_jsonrpc_over_http_reaches_durable_task_stream() {
    use codetether_api::{
        json,
        protocol::{
            models::Task,
            rpc::tasks::{AccessError, TaskAccess},
            v1::{self, dispatch, http_dispatch, stored_services::StoredServices, subscription},
        },
        tasks::Repository,
    };
    struct Access;
    impl TaskAccess for Access {
        fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
            if permission == "tasks:read" && id == "http-stream" {
                Ok(())
            } else {
                Err(AccessError::Forbidden)
            }
        }
    }
    let redis = support::Redis::start(None);
    let store = RedisTaskStore::new(redis.client());
    let now = Timestamp::now_naive_utc().unwrap();
    store
        .insert(
            &Task::from_value_at(
                &json::parse(
                    r#"{"id":"http-stream","contextId":"conversation","status":"pending"}"#,
                )
                .unwrap(),
                &now,
            )
            .unwrap(),
        )
        .unwrap();
    let tasks = Arc::new(TaskService::new(store));
    let writer = TaskService::new(RedisTaskStore::new(redis.client()));
    let broker = codetether_api::broker::Broker::new(redis.client());
    let mut updates = codetether_api::tasks::updates::TaskUpdates::subscribe(&broker).unwrap();
    let runtime_tasks = tasks.clone();
    let access = Arc::new(Access);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let (opened, ready) = std::sync::mpsc::sync_channel(1);
    let thread = std::thread::spawn(move || {
        http::serve(
            listener,
            ServerConfig::default(),
            shutdown,
            move |request| {
                let now = Timestamp::now_naive_utc().unwrap();
                let mut authorize = |_: &http::Request, method: &str, tenant: Option<&str>| {
                    if method == "SubscribeToTask" && tenant == Some("tenant") {
                        Ok(())
                    } else {
                        Err(dispatch::Error::Forbidden)
                    }
                };
                let mut submit =
                    |_: &v1::SendMessageRequest| -> Result<dispatch::Sent, dispatch::Error> {
                        panic!("unexpected submission")
                    };
                let mut services = StoredServices {
                    tasks: runtime_tasks.as_ref(),
                    access: access.as_ref(),
                    now: &now,
                    authorize_request: &mut authorize,
                    submit: &mut submit,
                };
                let result = http_dispatch::handle(&request, &mut services, |id, rpc_id, start| {
                    subscription::open(runtime_tasks.clone(), access.clone(), id, rpc_id, start)
                });
                opened.try_send(()).unwrap();
                result
            },
        )
        .unwrap()
    });
    let mut socket = TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let body = r#"{"jsonrpc":"2.0","id":"stream-call","method":"SubscribeToTask","params":{"id":"http-stream","tenant":"tenant"}}"#;
    write!(socket, "POST /a2a/jsonrpc HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nA2A-Version: 1.0\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
    ready.recv_timeout(Duration::from_secs(3)).unwrap();
    writer
        .cancel("http-stream", &Timestamp::now_naive_utc().unwrap())
        .unwrap();
    // The writer shares only Redis with the HTTP service. The notification's
    // stale state must not replace the terminal state loaded from storage.
    broker.publish_task_update("worker", &codetether_api::tasks::StatusEvent {
        id: "http-stream".into(),
        state: codetether_api::task_state::TaskState::Submitted,
        final_event: false,
    }, &Timestamp::now_naive_utc().unwrap()).unwrap();
    assert_eq!(updates.receive(&tasks, Duration::from_secs(2)).unwrap(),
        codetether_api::tasks::updates::Received::Refreshed);
    let mut output = String::new();
    socket.read_to_string(&mut output).unwrap();
    assert!(output.contains("text/event-stream"));
    assert!(output.contains("\"id\":\"stream-call\""));
    assert!(output.contains("TASK_STATE_SUBMITTED"));
    assert!(output.contains("TASK_STATE_CANCELED"));
    assert_eq!(output.matches("\"task\":").count(), 1);
    assert_eq!(output.matches("\"statusUpdate\":").count(), 1);
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
}

#[test]
fn streaming_submission_over_http_handles_messages_live_tasks_and_finished_tasks() {
    use codetether_api::{
        json,
        protocol::{
            models::Task,
            rpc::tasks::{AccessError, TaskAccess},
            v1::{self, dispatch, http_dispatch, stored_services::StoredServices, subscription},
        },
        tasks::Repository,
    };
    struct Access;
    impl TaskAccess for Access {
        fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
            if permission == "tasks:read" && id == "stream-submission" { Ok(()) }
            else { Err(AccessError::Forbidden) }
        }
    }
    for mode in ["message", "live", "finished"] {
        let redis = support::Redis::start(None);
        let writer = RedisTaskStore::new(redis.client());
        let tasks = Arc::new(TaskService::new(RedisTaskStore::new(redis.client())));
        let runtime_tasks = tasks.clone();
        let access = Arc::new(Access);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let (opened, ready) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || {
            http::serve(listener, ServerConfig::default(), shutdown, move |request| {
                let now = Timestamp::now_naive_utc().unwrap();
                let mut authorize = |_: &http::Request, method: &str, tenant: Option<&str>| {
                    if method == "SendStreamingMessage" && tenant == Some("tenant") { Ok(()) }
                    else { Err(dispatch::Error::Forbidden) }
                };
                let mut submit = |input: &v1::SendMessageRequest| {
                    assert!(input.configuration.as_ref().unwrap().return_immediately);
                    if mode == "message" {
                        let mut reply = input.message.clone();
                        reply.message_id = "reply".into();
                        reply.role = v1::Role::Agent;
                        return Ok(dispatch::Sent::Message(reply));
                    }
                    let stored = Task::from_value_at(&json::parse(r#"{"id":"stream-submission","contextId":"conversation","status":"pending","history":[{"messageId":"old","role":"user","parts":[{"text":"private history"}]}]}"#).unwrap(), &now).unwrap();
                    writer.insert(&stored).unwrap();
                    if mode == "finished" {
                        runtime_tasks.cancel("stream-submission", &now).unwrap();
                    }
                    // Deliberately return the submission snapshot. Stream setup
                    // must reload storage to observe completion before opening.
                    Ok(dispatch::Sent::Task(v1::Task::try_from(&stored).unwrap()))
                };
                let mut services = StoredServices {
                    tasks: runtime_tasks.as_ref(), access: access.as_ref(), now: &now,
                    authorize_request: &mut authorize, submit: &mut submit,
                };
                let output = http_dispatch::handle(&request, &mut services, |id, rpc_id, start| {
                    assert_ne!(mode, "message");
                    subscription::open(runtime_tasks.clone(), access.clone(), id, rpc_id, start)
                });
                opened.try_send(()).unwrap();
                output
            }).unwrap();
        });
        let mut socket = TcpStream::connect(addr).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let body = r#"{"jsonrpc":"2.0","id":"send-stream","method":"SendStreamingMessage","params":{"tenant":"tenant","message":{"messageId":"request","contextId":"conversation","role":"ROLE_USER","parts":[{"text":"run"}]},"configuration":{"returnImmediately":false,"historyLength":0}}}"#;
        write!(socket, "POST /a2a/jsonrpc HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nA2A-Version: 1.0\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        ready.recv_timeout(Duration::from_secs(3)).unwrap();
        if mode == "live" { tasks.cancel("stream-submission", &Timestamp::now_naive_utc().unwrap()).unwrap(); }
        let mut output = String::new();
        socket.read_to_string(&mut output).unwrap();
        assert!(output.contains("text/event-stream"), "{mode}: {output}");
        assert!(!output.contains("private history"));
        if mode == "message" {
            assert_eq!(output.matches("data: ").count(), 1);
            assert!(output.contains("\"messageId\":\"reply\""));
            assert!(!output.contains("\"task\":"));
        } else {
            assert_eq!(output.matches("\"task\":").count(), 1);
            assert!(output.contains("TASK_STATE_CANCELED"));
            assert_eq!(output.matches("\"statusUpdate\":").count(), usize::from(mode == "live"));
        }
        stop.store(true, Ordering::Release);
        thread.join().unwrap();
        assert_eq!(Arc::strong_count(&tasks), 1);
    }
}
