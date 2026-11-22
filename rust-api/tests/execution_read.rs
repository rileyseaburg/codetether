use codetether_api::{
    execution::{
        read::{Database, GET_SQL, LIST_SQL, Reader},
        repository::Error,
    },
    json::{self, Object, Value},
};
use std::cell::RefCell;
struct Db {
    rows: Result<Vec<Object>, Error>,
    calls: RefCell<Vec<(String, Vec<Value>)>>,
}
impl Database for Db {
    fn query_rows(&self, sql: &str, parameters: &[Value]) -> Result<Vec<Object>, Error> {
        self.calls
            .borrow_mut()
            .push((sql.into(), parameters.to_vec()));
        self.rows.clone()
    }
}
fn row(id: &str, tenant: &str) -> Object {
    let Value::Object(row) = json::parse(&format!(r#"{{"id":"{id}","tenant_id":"{tenant}","title":"Title","prompt":"Prompt","status":"pending","created_at":"2026-11-22T12:00:00Z","workspace_id":"workspace"}}"#)).unwrap() else { panic!() };
    row
}
fn db(rows: Result<Vec<Object>, Error>) -> Db {
    Db {
        rows,
        calls: RefCell::new(vec![]),
    }
}
#[test]
fn reads_bind_scope_and_ids_without_interpolating_sql() {
    let db = db(Ok(vec![row("task", "tenant")]));
    let reader = Reader::new(&db, "tenant").unwrap();
    assert_eq!(reader.get("task").unwrap().unwrap().id(), "task");
    assert_eq!(reader.list().unwrap().len(), 1);
    assert_eq!(
        *db.calls.borrow(),
        vec![
            (
                GET_SQL.into(),
                vec![Value::String("tenant".into()), Value::String("task".into())]
            ),
            (LIST_SQL.into(), vec![Value::String("tenant".into())])
        ]
    );
    let empty = self::db(Ok(vec![]));
    assert!(
        Reader::new(&empty, "tenant")
            .unwrap()
            .get("'; DROP TABLE tasks;--")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        empty.calls.borrow()[0].1[1],
        Value::String("'; DROP TABLE tasks;--".into())
    );
}
#[test]
fn malformed_foreign_duplicate_and_misidentified_rows_are_rejected() {
    for rows in [
        vec![row("task", "other")],
        vec![row("other", "tenant")],
        vec![row("task", "tenant"), row("task", "tenant")],
    ] {
        let db = db(Ok(rows));
        assert!(matches!(
            Reader::new(&db, "tenant").unwrap().get("task"),
            Err(Error::InvalidRecord)
        ));
    }
    for field in ["id", "title", "prompt", "status", "tenant_id", "created_at"] {
        let mut row = row("task", "tenant");
        row.remove(field);
        let db = db(Ok(vec![row]));
        assert!(matches!(
            Reader::new(&db, "tenant").unwrap().list(),
            Err(Error::InvalidRecord)
        ));
    }
    let db = db(Ok(vec![row("task", "tenant"), row("task", "tenant")]));
    assert!(matches!(
        Reader::new(&db, "tenant").unwrap().list(),
        Err(Error::InvalidRecord)
    ));
}
#[test]
fn invalid_scope_and_identifiers_do_not_query_and_failures_are_not_empty_results() {
    let db = db(Err(Error::Unavailable));
    assert!(Reader::new(&db, "").is_err());
    assert!(Reader::new(&db, "bad\0tenant").is_err());
    let reader = Reader::new(&db, "tenant").unwrap();
    assert!(reader.get("").is_err());
    assert!(reader.get("bad\0id").is_err());
    assert!(db.calls.borrow().is_empty());
    assert!(matches!(reader.get("task"), Err(Error::Unavailable)));
    assert!(matches!(reader.list(), Err(Error::Unavailable)));
}
