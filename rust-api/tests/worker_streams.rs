#![cfg(unix)]
use codetether_api::{
    http::{
        self, Outgoing, ServerConfig,
        events::EventStream,
        worker_streams::{Error, WorkerStreams},
    },
    json::Value,
};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
fn receive(stream: EventStream) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let pending = Mutex::new(Some(stream));
    let thread = std::thread::spawn(move || {
        http::serve(listener, ServerConfig::default(), shutdown, move |_| {
            Outgoing::Events(pending.lock().unwrap().take().unwrap())
        })
        .unwrap()
    });
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
        .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut output = String::new();
    socket.read_to_string(&mut output).unwrap();
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
    output
}
#[test]
fn racing_publication_and_resume_deliver_gap_then_live_without_loss_or_duplication() {
    let hub = WorkerStreams::new(1, 2, 256).unwrap();
    let epoch = hub.register("worker").unwrap();
    for n in 1_u64..=100 {
        hub.publish("worker", "status", &Value::from(n)).unwrap();
    }
    let barrier = Arc::new(Barrier::new(2));
    let ready = barrier.clone();
    let publisher = hub.clone();
    let thread = std::thread::spawn(move || {
        ready.wait();
        for n in 101_u64..=150 {
            publisher
                .publish("worker", "status", &Value::from(n))
                .unwrap();
        }
    });
    barrier.wait();
    let stream = hub
        .subscribe("worker", Some(&format!("{epoch}.50")))
        .unwrap();
    thread.join().unwrap();
    hub.unregister("worker").unwrap();
    let output = receive(stream);
    let numbers: Vec<u64> = output
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|n| n.parse().unwrap())
        .collect();
    assert_eq!(numbers, (51..=150).collect::<Vec<_>>());
    let ids: Vec<_> = output
        .lines()
        .filter_map(|line| line.strip_prefix("id: "))
        .collect();
    assert_eq!(ids.len(), 100);
    assert_eq!(ids[0], format!("{epoch}.51"));
    assert_eq!(ids[99], format!("{epoch}.150"));
}
#[test]
fn resync_prefix_precedes_new_live_events_when_replay_window_is_exceeded() {
    let hub = WorkerStreams::new(1, 1, 2).unwrap();
    let epoch = hub.register("worker").unwrap();
    for n in 1_u64..=1050 {
        hub.publish("worker", "status", &Value::from(n)).unwrap();
    }
    let stream = hub
        .subscribe("worker", Some(&format!("{epoch}.0")))
        .unwrap();
    hub.publish("worker", "status", &Value::from(1051_u64))
        .unwrap();
    hub.unregister("worker").unwrap();
    let output = receive(stream);
    let control = output.find("event: resync-required").unwrap();
    let live = output.find("event: status").unwrap();
    assert!(control < live);
    assert!(output.contains("window_exceeded"));
    assert!(output.contains("\"head_seq\":1050"));
    assert!(output.contains(&format!("id: {epoch}.1051")));
}
#[test]
fn dropping_old_subscription_cannot_remove_a_re_registered_workers_new_subscription() {
    let hub = WorkerStreams::new(1, 1, 1).unwrap();
    hub.register("worker").unwrap();
    let old = hub.subscribe("worker", None).unwrap();
    hub.unregister("worker").unwrap();
    hub.register("worker").unwrap();
    let new = hub.subscribe("worker", None).unwrap();
    drop(old);
    assert!(matches!(hub.subscribe("worker", None), Err(Error::Limit)));
    drop(new);
    assert!(hub.subscribe("worker", None).is_ok());
    assert!(matches!(hub.register("another"), Err(Error::Limit)));
    assert!(matches!(
        hub.subscribe("unknown", None),
        Err(Error::UnknownWorker)
    ));
}
#[test]
fn overflowing_live_subscriber_disconnects_but_retains_replay_for_reconnect() {
    let hub = WorkerStreams::new(1, 1, 1).unwrap();
    let epoch = hub.register("worker").unwrap();
    let slow = hub.subscribe("worker", None).unwrap();
    assert_eq!(
        hub.publish("worker", "status", &Value::from(1_u64))
            .unwrap(),
        1
    );
    assert_eq!(
        hub.publish("worker", "status", &Value::from(2_u64))
            .unwrap(),
        0
    );
    let replay = hub
        .subscribe("worker", Some(&format!("{epoch}.0")))
        .unwrap();
    hub.unregister("worker").unwrap();
    assert!(!receive(slow).contains("data:"));
    let output = receive(replay);
    assert!(output.contains("data: 1\n"));
    assert!(output.contains("data: 2\n"));
}

#[test]
fn connection_announcement_preserves_replay_order() {
    let hub = WorkerStreams::new(1, 1, 8).unwrap();
    let epoch = hub.register("worker").unwrap();
    hub.publish("worker", "progress", &Value::from(1_u64)).unwrap();
    let stream = hub.subscribe("worker", Some(&format!("{epoch}.0"))).unwrap()
        .prepend_event(codetether_api::http::events::Event::json(Some("connected"), None, &Value::Null).unwrap()).unwrap();
    hub.unregister("worker").unwrap();
    let output = receive(stream);
    assert!(output.find("event: connected").unwrap() < output.find("event: progress").unwrap());
    assert_eq!(output.matches("event: progress").count(), 1);
}
