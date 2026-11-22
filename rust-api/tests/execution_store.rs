use codetether_api::{
    execution::{
        AgentTask, cancel, read,
        repository::{Error, Repository},
        store::{PublicationStatus, Store},
    },
    json::{Object, Value},
    timestamp::Timestamp,
};
use std::{cell::Cell, rc::Rc};
struct Db {
    error: cancel::Error,
    writes: Rc<Cell<usize>>,
}
impl read::Database for Db {
    fn query_rows(&self, _: &str, _: &[Value]) -> Result<Vec<Object>, Error> {
        Err(Error::Unavailable)
    }
}
impl cancel::Database for Db {
    fn commit_cancellation(&mut self, _: &str, _: &[Value]) -> Result<Value, cancel::Error> {
        self.writes.set(self.writes.get() + 1);
        Err(self.error)
    }
}
#[test]
fn store_preserves_commit_uncertainty_and_never_retries_or_publishes_failed_writes() {
    let now = Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap();
    for (error, expected) in [
        (cancel::Error::OutcomeUnknown, Error::OutcomeUnknown),
        (cancel::Error::Unavailable, Error::Unavailable),
        (cancel::Error::InvalidResult, Error::InvalidRecord),
    ] {
        let writes = Rc::new(Cell::new(0));
        let store = Store::new(
            Db {
                error,
                writes: writes.clone(),
            },
            "tenant",
            |_: &AgentTask| -> Result<(), ()> { panic!("uncommitted write published") },
        )
        .unwrap();
        assert!(matches!(store.cancel_pending("task", &now), Err(actual) if actual == expected));
        assert_eq!(writes.get(), 1);
        assert_eq!(store.publication_status(), PublicationStatus::default());
        assert!(matches!(store.get("task"), Err(Error::Unavailable)));
        assert!(matches!(store.list(), Err(Error::Unavailable)));
    }
}
#[test]
fn invalid_scope_or_id_never_reaches_the_database() {
    let writes = Rc::new(Cell::new(0));
    let db = || Db {
        error: cancel::Error::Unavailable,
        writes: writes.clone(),
    };
    assert!(matches!(
        Store::new(db(), "", |_: &AgentTask| Ok::<(), ()>(())),
        Err(Error::InvalidRecord)
    ));
    let store = Store::new(db(), "tenant", |_: &AgentTask| Ok::<(), ()>(())).unwrap();
    let now = Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap();
    assert!(matches!(
        store.cancel_pending("", &now),
        Err(Error::InvalidRecord)
    ));
    assert_eq!(writes.get(), 0);
}
