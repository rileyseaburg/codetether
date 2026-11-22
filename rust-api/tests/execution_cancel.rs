use codetether_api::{
    execution::{
        cancel::{Database, Error, Outcome, Write},
        repository::CANCEL_SQL,
    },
    json::{self, Value},
    timestamp::Timestamp,
};
use std::cell::Cell;
struct Db {
    result: Option<Result<Value, Error>>,
    calls: usize,
    parameters: Vec<Value>,
}
impl Database for Db {
    fn commit_cancellation(&mut self, sql: &str, parameters: &[Value]) -> Result<Value, Error> {
        assert_eq!(sql, CANCEL_SQL);
        self.calls += 1;
        self.parameters = parameters.to_vec();
        self.result.take().expect("no write retry")
    }
}
fn now() -> Timestamp {
    Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap()
}
fn write() -> Write {
    Write::prepare("task", "tenant", &now()).unwrap()
}
fn success() -> Value {
    json::parse(r#"{"outcome":"cancelled","task":{"id":"task","tenant_id":"tenant","status":"cancelled","title":"Test","prompt":"work","created_at":"2026-11-21T12:00:00Z","updated_at":"2026-11-22T12:00:00Z","completed_at":"2026-11-22T12:00:00Z"}}"#).unwrap()
}
fn db(result: Result<Value, Error>) -> Db {
    Db {
        result: Some(result),
        calls: 0,
        parameters: vec![],
    }
}

#[test]
fn confirmed_commit_publishes_once_and_publication_failure_does_not_retry() {
    let mut db = db(Ok(success()));
    let published = Cell::new(0);
    let outcome = write()
        .commit(&mut db, |task| {
            published.set(published.get() + 1);
            assert_eq!(task.id(), "task");
            Err("broker unavailable")
        })
        .unwrap();
    let Outcome::Cancelled { task, publication } = outcome else {
        panic!()
    };
    assert_eq!(task.id(), "task");
    assert_eq!(publication, Err("broker unavailable"));
    assert_eq!(db.calls, 1);
    assert_eq!(published.get(), 1);
    assert_eq!(
        db.parameters,
        vec![
            Value::String("task".into()),
            Value::String("tenant".into()),
            Value::String("2026-11-22T12:00:00Z".into())
        ]
    );
}
#[test]
fn uncertain_or_failed_commits_never_publish_or_retry() {
    for error in [
        Error::OutcomeUnknown,
        Error::Unavailable,
        Error::InvalidResult,
    ] {
        let mut db = db(Err(error));
        let result = write().commit(&mut db, |_| -> Result<(), ()> {
            panic!("unconfirmed write published")
        });
        assert!(matches!(result, Err(e) if e == error));
        assert_eq!(db.calls, 1);
    }
}
#[test]
fn denied_states_never_publish_and_invalid_scope_never_creates_a_write() {
    for name in ["missing", "not_cancelable"] {
        let mut db = db(Ok(json::parse(&format!(
            r#"{{"outcome":"{name}","task":null}}"#
        ))
        .unwrap()));
        let outcome = write()
            .commit(&mut db, |_| -> Result<(), ()> {
                panic!("no change published")
            })
            .unwrap();
        assert!(matches!(
            (name, outcome),
            ("missing", Outcome::Missing) | ("not_cancelable", Outcome::NotCancelable)
        ));
    }
    for (id, tenant) in [("", "tenant"), ("task", ""), ("bad\0id", "tenant")] {
        assert!(matches!(
            Write::prepare(id, tenant, &now()),
            Err(Error::InvalidScope)
        ));
    }
    let mut db = db(Err(Error::Unavailable));
    let _ = Write::prepare("'; DROP TABLE tasks;--", "tenant", &now())
        .unwrap()
        .commit(&mut db, |_| Ok::<(), ()>(()));
    assert_eq!(
        db.parameters[0],
        Value::String("'; DROP TABLE tasks;--".into())
    );
}
#[test]
fn returned_identity_state_and_timestamps_must_match_the_write() {
    for (field, value) in [
        ("id", "foreign"),
        ("tenant_id", "other"),
        ("status", "running"),
        ("updated_at", "2026-11-21T12:00:00Z"),
        ("completed_at", "bad"),
        ("created_at", "bad"),
    ] {
        let Value::Object(mut envelope) = success() else {
            panic!()
        };
        let Some(Value::Object(mut task)) = envelope.remove("task") else {
            panic!()
        };
        task.insert(field.into(), Value::String(value.into()));
        envelope.insert("task".into(), Value::Object(task));
        let mut db = db(Ok(Value::Object(envelope)));
        assert!(matches!(
            write().commit(&mut db, |_| -> Result<(), ()> {
                panic!("invalid row published")
            }),
            Err(Error::InvalidResult)
        ));
    }
    for invalid in [
        "null",
        "[]",
        "{}",
        r#"{"outcome":"missing","task":{}}"#,
        r#"{"outcome":"other","task":null}"#,
    ] {
        let mut db = db(Ok(json::parse(invalid).unwrap()));
        assert!(matches!(
            write().commit(&mut db, |_| -> Result<(), ()> {
                panic!("invalid result published")
            }),
            Err(Error::InvalidResult)
        ));
    }
}
