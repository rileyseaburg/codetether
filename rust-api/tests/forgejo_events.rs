use codetether_api::{
    forgejo::{
        events::{self, Event},
        publisher::{self, Error, Existing, Transport},
    },
    json::{self, Object, Value},
};
fn message(raw: &str) -> Object {
    let Value::Object(v) = json::parse(raw).unwrap() else {
        panic!()
    };
    v
}
#[test]
fn ids_are_stable_across_windows_and_redaction_precedes_identity() {
    let first = message(r#"{"id":"first","role":"user","content":"hello"}"#);
    let second = message(
        r#"{"id":"second","role":"assistant","authorization":"secret-one","tool_calls":[{"name":"read","arguments":{"API-Key":"secret-two"},"codetether_event_type":"tool.call","result":"present"}]}"#,
    );
    let all = events::normalize("task", &[first, second.clone()]).unwrap();
    let tail = events::normalize("task", std::slice::from_ref(&second)).unwrap();
    assert_eq!(&all[1..], tail.as_slice());
    assert_eq!(all[0].kind(), "user.message");
    assert_eq!(tail[1].kind(), "tool.call");
    let encoded = json::encode(&Value::Object(tail[0].payload().clone()));
    assert!(!encoded.contains("secret-one"));
    assert!(!encoded.contains("secret-two"));
    assert!(encoded.contains("[REDACTED]"));
    assert!(!tail[1].payload().contains_key("codetether_event_type"));
    let mut changed = second.clone();
    changed.insert("authorization".into(), Value::String("rotated".into()));
    assert_eq!(events::normalize("task", &[changed]).unwrap(), tail);
    assert_ne!(
        events::normalize("other-task", &[second]).unwrap()[0].external_id(),
        tail[0].external_id()
    );
}
#[test]
fn roles_fallback_tool_types_and_invalid_input() {
    let rows = [
        message(r#"{"id":"a","role":"reasoning","tool_calls":{"name":"run","output":"done"}}"#),
        message(r#"{"id":"b","role":"system"}"#),
    ];
    let normalized = events::normalize("task", &rows).unwrap();
    assert_eq!(
        normalized.iter().map(|e| e.kind()).collect::<Vec<_>>(),
        ["agent.reasoning", "tool.result", "system.message"]
    );
    assert!(events::normalize("task", &[Object::new()]).is_err());
    assert!(events::normalize("task", &[rows[0].clone(), rows[0].clone()]).is_err());
    let mut oversized = rows[1].clone();
    oversized.insert("content".into(), Value::String("x".repeat(2 * 1024 * 1024)));
    assert!(events::normalize("task", &[oversized]).is_err());
}
struct Remote {
    rows: Vec<(u64, Event)>,
    fail_after_commit: bool,
    requests: usize,
}
impl Transport for Remote {
    fn list(&mut self) -> Result<Vec<Existing>, Error> {
        Ok(self
            .rows
            .iter()
            .map(|(n, e)| Existing {
                sequence: *n,
                external_id: e.external_id().to_owned(),
            })
            .collect())
    }
    fn append(&mut self, n: u64, e: &Event) -> Result<(), Error> {
        self.requests += 1;
        self.rows.push((n, e.clone()));
        if self.fail_after_commit {
            self.fail_after_commit = false;
            Err(Error::OutcomeUnknown)
        } else {
            Ok(())
        }
    }
}
#[test]
fn uncertain_append_stops_and_retry_relists_without_duplicates() {
    let events = events::normalize(
        "task",
        &[message(r#"{"id":"a"}"#), message(r#"{"id":"b"}"#)],
    )
    .unwrap();
    let mut remote = Remote {
        rows: vec![],
        fail_after_commit: true,
        requests: 0,
    };
    assert_eq!(
        publisher::publish(&mut remote, &events),
        Err(Error::OutcomeUnknown)
    );
    assert_eq!(remote.requests, 1);
    assert_eq!(publisher::publish(&mut remote, &events), Ok(1));
    assert_eq!(
        remote.rows.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(publisher::publish(&mut remote, &events), Ok(0));
    assert_eq!(remote.requests, 2);
}

#[test]
fn excessive_nesting_and_remote_sequence_conflicts_are_rejected() {
    let mut nested = Value::Null;
    for _ in 0..40 {
        nested = Value::Array(vec![nested]);
    }
    let mut row = message(r#"{"id":"deep"}"#);
    row.insert("nested".into(), nested);
    assert!(events::normalize("task", &[row]).is_err());
    let events = events::normalize(
        "task",
        &[message(r#"{"id":"a"}"#), message(r#"{"id":"b"}"#)],
    )
    .unwrap();
    let mut remote = Remote {
        rows: vec![(7, events[0].clone()), (7, events[1].clone())],
        fail_after_commit: false,
        requests: 0,
    };
    assert_eq!(
        publisher::publish(&mut remote, &events),
        Err(Error::Invalid)
    );
    assert_eq!(remote.requests, 0);
    remote.rows = vec![(u64::MAX, events[0].clone())];
    assert_eq!(
        publisher::publish(&mut remote, &events),
        Err(Error::Invalid)
    );
    assert_eq!(remote.requests, 0);
}

#[test]
fn typed_tool_events_keep_type_payload_and_distinct_identity() {
    let row = message(
        r#"{"id":"typed","role":"assistant","content":"tool activity","tool_calls":[
        {"codetether_event_type":"tool.call","name":"write","output":""},
        {"codetether_event_type":"tool.result","name":"read"},
        {"codetether_event_type":"tool.call","name":"bash"},
        {"codetether_event_type":"tool.call","name":"bash"},
        {"name":"legacy","output":"done"},
        {"name":"legacy"},null,"text",42,[]
    ]}"#,
    );
    let normalized = events::normalize("task", &[row]).unwrap();
    assert_eq!(
        normalized.iter().map(Event::kind).collect::<Vec<_>>(),
        [
            "agent.message",
            "tool.call",
            "tool.result",
            "tool.call",
            "tool.call",
            "tool.result",
            "tool.call"
        ]
    );
    assert_eq!(
        normalized[2].payload().get("name"),
        Some(&Value::String("read".into()))
    );
    assert!(
        normalized
            .iter()
            .skip(1)
            .all(|e| !e.payload().contains_key("codetether_event_type"))
    );
    let ids = normalized
        .iter()
        .map(Event::external_id)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), normalized.len());
    let mut remote = Remote {
        rows: vec![],
        fail_after_commit: false,
        requests: 0,
    };
    assert_eq!(publisher::publish(&mut remote, &normalized), Ok(7));
    assert_eq!(
        remote
            .rows
            .iter()
            .map(|(sequence, _)| *sequence)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7]
    );
    assert_eq!(publisher::publish(&mut remote, &normalized), Ok(0));
}

#[test]
fn publication_continues_after_prior_stages_without_sequence_gaps() {
    let prior = events::normalize(
        "prior-stage",
        &[message(r#"{"id":"prior","role":"system"}"#)],
    )
    .unwrap();
    let next = events::normalize(
        "next-stage",
        &[
            message(r#"{"id":"first","role":"human"}"#),
            message(r#"{"id":"second","role":"assistant"}"#),
        ],
    )
    .unwrap();
    let mut remote = Remote {
        rows: vec![(4, prior[0].clone()), (5, next[0].clone())],
        fail_after_commit: false,
        requests: 0,
    };
    assert_eq!(publisher::publish(&mut remote, &next), Ok(1));
    assert_eq!(remote.rows.last().unwrap().0, 6);
    assert_eq!(
        remote.rows.last().unwrap().1.external_id(),
        next[1].external_id()
    );
    assert_eq!(remote.requests, 1);
    assert_eq!(publisher::publish(&mut remote, &next), Ok(0));
}
