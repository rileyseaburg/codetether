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

#[test]
fn resource_resolution_uses_stored_tenant_and_does_not_trust_metadata_ownership() {
    use codetether_api::{
        json,
        policy::access::{ResourceResolver, ResourceScope},
        protocol::rpc::tasks::AccessError,
    };
    struct Rows(Vec<Object>);
    impl read::Database for Rows {
        fn query_rows(&self, sql: &str, parameters: &[Value]) -> Result<Vec<Object>, Error> {
            assert_eq!(sql, read::GET_SQL);
            assert_eq!(
                parameters,
                &[Value::String("tenant".into()), Value::String("task".into())]
            );
            Ok(self.0.clone())
        }
    }
    impl cancel::Database for Rows {
        fn commit_cancellation(&mut self, _: &str, _: &[Value]) -> Result<Value, cancel::Error> {
            panic!("resolution mutated storage")
        }
    }
    let Value::Object(row) = json::parse(r#"{"id":"task","tenant_id":"tenant","title":"Title","prompt":"Prompt","status":"pending","created_at":"2026-11-22T12:00:00Z","metadata":{"owner_id":"forged","tenant_id":"foreign"}}"#).unwrap() else { panic!() };
    let store = Store::new(Rows(vec![row.clone()]), "tenant", |_: &AgentTask| {
        Ok::<(), ()>(())
    })
    .unwrap();
    let resource = store.resolve("task").unwrap();
    assert_eq!(resource.id, "task");
    assert!(matches!(resource.scope, ResourceScope::Tenant(ref id) if id == "tenant"));
    assert_eq!(resource.owner_id, None);
    let missing = Store::new(Rows(vec![]), "tenant", |_: &AgentTask| Ok::<(), ()>(())).unwrap();
    assert!(matches!(
        missing.resolve("task"),
        Err(AccessError::Forbidden)
    ));
    let mut wrong = row;
    wrong.insert("tenant_id".into(), Value::String("foreign".into()));
    let corrupt = Store::new(
        Rows(vec![wrong]),
        "tenant",
        |_: &AgentTask| Ok::<(), ()>(()),
    )
    .unwrap();
    assert!(matches!(
        corrupt.resolve("task"),
        Err(AccessError::Unavailable)
    ));
    let failed = Store::new(
        Db {
            error: cancel::Error::Unavailable,
            writes: Rc::new(Cell::new(0)),
        },
        "tenant",
        |_: &AgentTask| Ok::<(), ()>(()),
    )
    .unwrap();
    assert!(matches!(
        failed.resolve("task"),
        Err(AccessError::Unavailable)
    ));
}
