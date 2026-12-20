//! Real-channel acceptance tests; no mocks. Example: `super::parse_cursor(Some("2"))`.
use super::*;
use std::{sync::{atomic::{AtomicBool, Ordering}, Barrier}, time::{Duration, SystemTime}};
fn frame(seq: u64) -> Event { Event::json(Some("change"), Some(&seq.to_string()), &Value::Null).unwrap() }
fn output(stream: EventStream, count: usize) -> Vec<u8> {
    let stream = stream.with_deadline(SystemTime::now() + Duration::from_secs(2)).unwrap();
    let stop = AtomicBool::new(false);
    let (mut bytes, mut received) = (Vec::new(), 0);
    stream.drive(&stop, |part| {
        bytes.extend_from_slice(part); received += 1;
        if received == count { stop.store(true, Ordering::Release); }
        Ok(())
    }).unwrap();
    assert_eq!(received, count); bytes
}
#[test]
fn live_delivery_and_tenant_isolation() {
    let bus = BoardStreams::new(2, 1, 2).unwrap();
    let first = bus.subscribe("t1", "b1", None).unwrap();
    let second = bus.subscribe("t2", "b1", None).unwrap();
    assert_eq!(bus.publish("t1", "b1", 1, "change", &Value::Null), Ok(1));
    assert_eq!(bus.publish("t2", "b1", 2, "change", &Value::Null), Ok(1));
    assert_eq!(output(first, 1), b"event: change\nid: 1\ndata: null\n\n");
    assert_eq!(output(second, 1), frame(2).as_bytes());
}
#[test]
fn replay_is_strict_ordered_and_does_not_consume_live_capacity() {
    let bus = BoardStreams::new(1, 1, 1).unwrap();
    for seq in 1..=3 { assert_eq!(bus.publish("t", "b", seq, "change", &Value::Null), Ok(0)); }
    let stream = bus.subscribe("t", "b", Some(1)).unwrap();
    assert_eq!(bus.publish("t", "b", 4, "change", &Value::Null), Ok(1));
    assert_eq!(output(stream, 3), [frame(2).as_bytes(), frame(3).as_bytes(), frame(4).as_bytes()].concat());
}
#[test]
fn drop_and_overflow_free_subscriber_slots() {
    let bus = BoardStreams::new(1, 1, 1).unwrap();
    let stream = bus.subscribe("t", "b", None).unwrap();
    assert!(matches!(bus.subscribe("t", "b", None), Err(Error::Limit)));
    drop(stream);
    let slow = bus.subscribe("t", "b", None).unwrap();
    assert_eq!(bus.publish("t", "b", 1, "change", &Value::Null), Ok(1));
    assert_eq!(bus.publish("t", "b", 2, "change", &Value::Null), Ok(0));
    let replacement = bus.subscribe("t", "b", None).unwrap(); drop(slow);
    assert!(matches!(bus.subscribe("t", "b", None), Err(Error::Limit))); drop(replacement);
}
#[test]
fn ring_enforces_both_budgets_and_sorts_filtered_sequences() {
    let mut ring = ring::ReplayRing::new(2, usize::MAX);
    for seq in [3, 2, 1] { ring.push(seq, frame(seq)); }
    assert_eq!(ring.after(0).iter().map(|e| e.as_bytes()).collect::<Vec<_>>(), vec![frame(1).as_bytes(), frame(2).as_bytes()]);
    assert_eq!(ring.after(1).len(), 1);
    let mut bytes = ring::ReplayRing::new(5, frame(1).as_bytes().len());
    bytes.push(1, frame(1)); bytes.push(2, frame(2)); assert_eq!(bytes.after(0).len(), 1);
    for (count, size) in [(0, usize::MAX), (1, 0), (1, 1)] {
        let mut empty = ring::ReplayRing::new(count, size); empty.push(1, frame(1)); assert!(empty.after(0).is_empty());
    }
}
#[test]
fn cursor_limits_errors_and_monotonicity() {
    for raw in [None, Some(""), Some("-1"), Some("+1"), Some("1.0"), Some("18446744073709551616")] { assert_eq!(parse_cursor(raw), None); }
    assert_eq!(parse_cursor(Some(" 42 \t")), Some(42)); assert_eq!(parse_cursor(Some("0")), Some(0));
    for args in [(0, 1, 1), (1, 0, 1), (1, 1, 0), (1, 1, 1025)] { assert!(matches!(BoardStreams::new(args.0, args.1, args.2), Err(Error::Limit))); }
    let bus = BoardStreams::new(1, 1, 1).unwrap(); bus.publish("t", "b", 1, "change", &Value::Null).unwrap();
    assert_eq!(bus.publish("t", "b", 1, "change", &Value::Null), Err(Error::Limit));
    assert_eq!(bus.publish("t", "b", 2, "bad\nname", &Value::Null), Err(Error::Event(EventError::InvalidField)));
    assert!(matches!(bus.subscribe("t", "other", None), Err(Error::Limit)));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { let _guard = bus.state.lock().unwrap(); panic!("poison"); }));
    assert!(matches!(bus.subscribe("t", "b", None), Err(Error::Unavailable)));
}
#[test]
fn concurrent_replay_live_handoff_has_no_gap_or_duplicate() {
    let bus = BoardStreams::new(1, 1, 2).unwrap(); bus.publish("t", "b", 1, "change", &Value::Null).unwrap();
    let barrier = Arc::new(Barrier::new(2)); let (publisher, gate) = (bus.clone(), barrier.clone());
    let thread = std::thread::spawn(move || { gate.wait(); publisher.publish("t", "b", 2, "change", &Value::Null).unwrap(); });
    barrier.wait(); let stream = bus.subscribe("t", "b", Some(0)).unwrap(); thread.join().unwrap();
    bus.publish("t", "b", 3, "change", &Value::Null).unwrap();
    assert_eq!(output(stream, 3), [frame(1).as_bytes(), frame(2).as_bytes(), frame(3).as_bytes()].concat());
}