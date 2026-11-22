//! Parameterized message persistence plan. Execution belongs to the database
//! adapter; zero returned rows is denial, never a successful cache update.
use super::access::SessionBinding;
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const WORKER_UPSERT_SQL: &str = include_str!("../../sql/upsert_worker_session_message.sql");
pub const UPSERT_SQL: &str = include_str!("../../sql/upsert_session_message.sql");
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    WrongSession,
    InvalidIdentifier,
    InvalidTimestamp,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Store {
        result: Result<Vec<String>, CommitError>,
        calls: usize,
    }
    impl Database for Store {
        fn commit_message(
            &mut self,
            sql: &str,
            parameters: &[Value],
        ) -> Result<Vec<String>, CommitError> {
            assert_eq!(sql, UPSERT_SQL);
            assert_eq!(parameters, &[Value::String("message".into())]);
            self.calls += 1;
            self.result.clone()
        }
    }
    fn plan() -> Write {
        Write {
            parameters: vec![Value::String("message".into())],
            expected_id: "message".into(),
            sql: UPSERT_SQL,
        }
    }
    #[test]
    fn failed_or_unconfirmed_writes_never_publish_or_retry() {
        for (result, expected) in [
            (Err(CommitError::Unavailable), CommitError::Unavailable),
            (
                Err(CommitError::OutcomeUnknown),
                CommitError::OutcomeUnknown,
            ),
            (Ok(vec![]), CommitError::Denied),
            (Ok(vec!["other".into()]), CommitError::InvalidResult),
            (
                Ok(vec!["message".into(), "message".into()]),
                CommitError::InvalidResult,
            ),
        ] {
            let mut store = Store { result, calls: 0 };
            let result = plan().commit(&mut store, || -> Result<(), ()> {
                panic!("unconfirmed write published")
            });
            assert!(matches!(result, Err(error) if error == expected));
            assert_eq!(store.calls, 1);
        }
    }
    #[test]
    fn publication_failure_preserves_confirmed_commit() {
        for publication in [Ok(()), Err("cache unavailable")] {
            let mut store = Store {
                result: Ok(vec!["message".into()]),
                calls: 0,
            };
            let calls = Cell::new(0);
            let committed = plan()
                .commit(&mut store, || {
                    calls.set(calls.get() + 1);
                    publication
                })
                .unwrap();
            assert_eq!(committed.publication, publication);
            assert_eq!(store.calls, 1);
            assert_eq!(calls.get(), 1);
        }
    }
}
/// Contains conversation content. Intentionally no Debug implementation.
pub struct Write {
    parameters: Vec<Value>,
    expected_id: String,
    sql: &'static str,
}
/// The adapter must return rows only after COMMIT is confirmed. If the
/// connection is lost while committing, report OutcomeUnknown, never retry.
pub trait Database {
    fn commit_message(
        &mut self,
        sql: &str,
        parameters: &[Value],
    ) -> Result<Vec<String>, CommitError>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitError {
    Unavailable,
    OutcomeUnknown,
    Denied,
    InvalidResult,
}
/// A cache failure does not undo a confirmed database commit. Callers must not
/// retry the message write merely because publication needs repair.
pub struct Committed<E> {
    pub publication: Result<(), E>,
}
impl Write {
    pub(super) fn for_worker(mut self, worker: &str) -> Self {
        self.sql = WORKER_UPSERT_SQL;
        self.parameters.push(Value::String(worker.into()));
        self
    }

    pub fn parameters(&self) -> &[Value] {
        &self.parameters
    }

    /// Consumes the plan and calls publication exactly once, only after one
    /// matching returned ID and a confirmed commit. This never retries either
    /// operation. The publisher can update Redis/memory or enqueue repair.
    pub fn commit<E>(
        self,
        database: &mut impl Database,
        publish: impl FnOnce() -> Result<(), E>,
    ) -> Result<Committed<E>, CommitError> {
        let rows = database.commit_message(self.sql, &self.parameters)?;
        match rows.as_slice() {
            [] => Err(CommitError::Denied),
            [id] if id == &self.expected_id => Ok(Committed {
                publication: publish(),
            }),
            _ => Err(CommitError::InvalidResult),
        }
    }
}
pub fn prepare(
    session: &SessionBinding<'_>,
    message: &Object,
    now: &Timestamp,
) -> Result<Write, Error> {
    if !session.may_write() {
        return Err(Error::Forbidden);
    }
    let id = match message.get("id") {
        Some(Value::String(id)) if !id.is_empty() => id,
        _ => return Err(Error::InvalidIdentifier),
    };
    if message.get("session_id") != Some(&Value::String(session.id().into())) {
        return Err(Error::WrongSession);
    }
    let created = match message.get("created_at") {
        None | Some(Value::Null) => now.clone(),
        Some(value) => Timestamp::from_value(value).map_err(|_| Error::InvalidTimestamp)?,
    };
    let field = |key: &str| message.get(key).cloned().unwrap_or(Value::Null);
    let tokens = message
        .get("tokens")
        .cloned()
        .unwrap_or(Value::Object(Object::new()));
    let tools = message
        .get("tool_calls")
        .cloned()
        .unwrap_or(Value::Array(vec![]));
    Ok(Write {
        expected_id: id.clone(),
        sql: UPSERT_SQL,
        parameters: vec![
            Value::String(id.clone()),
            Value::String(session.id().into()),
            field("role"),
            field("content"),
            field("model"),
            field("cost"),
            Value::String(json::encode(&tokens)),
            Value::String(json::encode(&tools)),
            Value::String(created.isoformat()),
            Value::String(session.workspace().id().into()),
            Value::String(session.workspace().tenant_id().into()),
        ],
    })
}
