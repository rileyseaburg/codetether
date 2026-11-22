use codetether_api::{
    http::{
        events::Event,
        replay::{Resume, Sequencer, SequencerStore, decide_resume, is_sequenced},
    },
    json::{self, Value},
};
fn data(frame: &Event) -> Value {
    let frame = std::str::from_utf8(frame.as_bytes()).unwrap();
    let payload = frame
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap();
    json::parse(payload).unwrap()
}
#[test]
fn resume_decisions_match_canonical_python_cursors() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/resume.json")).unwrap() else {
        panic!()
    };
    assert_eq!(cases.len(), 55);
    for case in cases {
        let Value::Object(case) = case else { panic!() };
        let id = match &case["id"] {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        };
        let lowest = match &case["lowest"] {
            Value::Number(n) => Some(n.as_str().parse().unwrap()),
            _ => None,
        };
        let expected = match &case["action"] {
            Value::String(action) if action == "cold" => Resume::Cold,
            Value::String(action) if action == "resync_epoch" => Resume::EpochMismatch,
            Value::String(action) if action == "resync_window" => Resume::WindowExceeded,
            _ => {
                let Value::Number(n) = &case["after"] else {
                    panic!()
                };
                Resume::ReplayAfter(n.as_str().parse().unwrap())
            }
        };
        assert_eq!(decide_resume(id, "current", lowest), expected);
    }
}
#[test]
fn missed_frames_replay_identically_while_advisories_never_consume_ids() {
    let mut seq = Sequencer::new("epoch".into(), 1024, 4 * 1024 * 1024).unwrap();
    for name in [
        "connected",
        "heartbeat",
        "task_available",
        "resync-required",
    ] {
        assert!(!is_sequenced(name));
        let frame = seq.emit(name, &Value::Null).unwrap();
        assert!(
            !std::str::from_utf8(frame.as_bytes())
                .unwrap()
                .contains("id:")
        );
    }
    let mut originals = Vec::new();
    for number in 1_u64..=100 {
        originals.push(seq.emit("task_result", &Value::from(number)).unwrap());
    }
    let replay = seq.resume(Some("epoch.50")).unwrap();
    assert_eq!(replay.len(), 50);
    for (actual, expected) in replay.iter().zip(&originals[50..]) {
        assert_eq!(actual.as_bytes(), expected.as_bytes());
    }
    assert_eq!(seq.next_sequence(), 101);
    assert!(seq.resume(Some("epoch.100")).unwrap().is_empty());
}
#[test]
fn window_and_epoch_changes_send_unsequenced_resync() {
    let mut seq = Sequencer::new("epoch".into(), 2, 4096).unwrap();
    for number in 1_u64..=4 {
        seq.emit("status", &Value::from(number)).unwrap();
    }
    assert_eq!(seq.lowest_retained(), Some(3));
    assert_eq!(seq.resume(Some("epoch.2")).unwrap().len(), 2);
    for (cursor, reason) in [
        ("epoch.1", "window_exceeded"),
        ("previous.4", "epoch_mismatch"),
    ] {
        let frames = seq.resume(Some(cursor)).unwrap();
        assert_eq!(frames.len(), 1);
        let Value::Object(payload) = data(&frames[0]) else {
            panic!()
        };
        assert_eq!(payload["reason"], Value::String(reason.into()));
        assert_eq!(payload["head_seq"], Value::from(4_u64));
        assert!(
            !std::str::from_utf8(frames[0].as_bytes())
                .unwrap()
                .contains("id:")
        );
    }
    assert_eq!(seq.next_sequence(), 5);
}
#[test]
fn byte_bounds_use_utf8_bytes_and_oversized_frames_evict_cleanly() {
    let mut seq = Sequencer::new("epoch".into(), 10, 10).unwrap();
    seq.emit("status", &Value::String("🦀".repeat(20))).unwrap();
    assert_eq!(seq.lowest_retained(), None);
    assert_eq!(seq.retained_bytes(), 0);
    assert_eq!(seq.resume(Some("epoch.1")).unwrap().len(), 1);
    let before = seq.next_sequence();
    assert!(seq.emit("bad\nname", &Value::Null).is_err());
    assert_eq!(seq.next_sequence(), before);
}
#[cfg(unix)]
#[test]
fn store_retains_worker_epoch_across_connections_and_bounds_registration() {
    let mut store = SequencerStore::new(1).unwrap();
    let first = store.get_or_create("worker").unwrap();
    let epoch = first.epoch().to_owned();
    assert_eq!(epoch.len(), 12);
    assert!(epoch.bytes().all(|b| b.is_ascii_hexdigit()));
    first.emit("status", &Value::Null).unwrap();
    let second = store.get_or_create("worker").unwrap();
    assert_eq!(second.epoch(), epoch);
    assert_eq!(second.next_sequence(), 2);
    assert!(store.get_or_create("other").is_err());
    store.remove("worker");
    assert!(store.get_or_create("other").is_ok());
}
