//! Native transport adapter for the tenant-scoped execution repository.
//! It owns its connection and transaction boundaries; no reconnect or retry.
use super::{ResultSet, Session, Transaction};
use crate::{
    execution::{
        cancel, read,
        repository::{self, Error},
    },
    json::{self, Object, Value},
};
use std::{cell::RefCell, path::Path, time::Duration};

pub struct Database {
    session: RefCell<Option<Session>>,
}
impl Database {
    pub fn from_config(config: &super::usage::Config) -> Result<Self, super::Error> {
        Ok(Self { session: RefCell::new(Some(config.connect()?)) })
    }
    pub fn connect(
        path: &Path,
        user: &str,
        database: &str,
        timeout: Duration,
    ) -> Result<Self, super::Error> {
        Ok(Self {
            session: RefCell::new(Some(Session::connect(path, user, database, timeout)?)),
        })
    }
}
fn parameters(values: &[Value], count: usize) -> Result<Vec<Option<&str>>, ()> {
    if values.len() != count {
        return Err(());
    }
    values
        .iter()
        .map(|value| match value {
            Value::String(value) if !value.contains('\0') && value.len() <= 1024 * 1024 => {
                Ok(Some(value.as_str()))
            }
            _ => Err(()),
        })
        .collect()
}
fn rows(result: ResultSet, state: Transaction) -> Result<Vec<Object>, ()> {
    if result.transaction != state
        || result.columns.len() != 1
        || !result.command.starts_with("SELECT ")
    {
        return Err(());
    }
    result
        .rows
        .into_iter()
        .map(|row| {
            let [Some(value)] = row.as_slice() else {
                return Err(());
            };
            match json::parse(value) {
                Ok(Value::Object(row)) => Ok(row),
                _ => Err(()),
            }
        })
        .collect()
}
impl read::Database for Database {
    fn query_rows(&self, sql: &str, values: &[Value]) -> Result<Vec<Object>, Error> {
        let count = if sql == read::GET_SQL {
            2
        } else if sql == read::LIST_SQL {
            1
        } else {
            return Err(Error::InvalidRecord);
        };
        let parameters = parameters(values, count).map_err(|_| Error::InvalidRecord)?;
        let mut slot = self
            .session
            .try_borrow_mut()
            .map_err(|_| Error::Unavailable)?;
        let session = slot.as_mut().ok_or(Error::Unavailable)?;
        let result = session
            .query(sql, &parameters)
            .map_err(|_| Error::Unavailable)
            .and_then(|r| rows(r, Transaction::Idle).map_err(|_| Error::InvalidRecord));
        if result.is_err() {
            slot.take();
        }
        result
    }
}
impl cancel::Database for Database {
    fn commit_cancellation(&mut self, sql: &str, values: &[Value]) -> Result<Value, cancel::Error> {
        if sql != repository::CANCEL_SQL {
            return Err(cancel::Error::InvalidScope);
        }
        let parameters = parameters(values, 3).map_err(|_| cancel::Error::InvalidScope)?;
        let slot = self.session.get_mut();
        let session = slot.as_mut().ok_or(cancel::Error::Unavailable)?;
        let result = (|| {
            let begun = session
                .query("BEGIN", &[])
                .map_err(|_| cancel::Error::Unavailable)?;
            if begun.command != "BEGIN" || begun.transaction != Transaction::InTransaction {
                return Err(cancel::Error::InvalidResult);
            }
            let selected = session
                .query(sql, &parameters)
                .map_err(|_| cancel::Error::Unavailable)?;
            let mut selected = rows(selected, Transaction::InTransaction)
                .map_err(|_| cancel::Error::InvalidResult)?;
            if selected.len() != 1 {
                return Err(cancel::Error::InvalidResult);
            }
            if selected[0].get("outcome") == Some(&Value::String("cancelled".into())) {
                super::decision_audit::settle_task(
                    session,
                    parameters[1].ok_or(cancel::Error::InvalidScope)?,
                    parameters[0].ok_or(cancel::Error::InvalidScope)?,
                ).map_err(|_| cancel::Error::Unavailable)?;
            }
            let committed = session
                .query("COMMIT", &[])
                .map_err(|_| cancel::Error::OutcomeUnknown)?;
            if committed.command != "COMMIT" || committed.transaction != Transaction::Idle {
                return Err(cancel::Error::OutcomeUnknown);
            }
            Ok(Value::Object(selected.remove(0)))
        })();
        // Closing also rolls back a still-open transaction on pre-commit failure.
        // An error while COMMIT was in flight retains its unknown-outcome marker.
        if result.is_err() {
            slot.take();
        }
        result
    }
}
