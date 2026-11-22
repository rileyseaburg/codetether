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
