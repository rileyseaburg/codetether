//! Commit-aware execution cancellation. Scope must come from the authenticated
//! caller; preparing this write does not replace MCP/resource authorization.
use super::{AgentTask, repository::CANCEL_SQL};
use crate::{
    json::Value,
    timestamp::{ProtoTimestamp, Timestamp},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidScope,
    Unavailable,
    OutcomeUnknown,
    InvalidResult,
}
pub trait Database {
    /// Bind parameters on a dedicated transaction. Return a result only after
    /// COMMIT succeeds. A lost commit acknowledgement is OutcomeUnknown, never
    /// a known rollback; do not reconnect/retry this mutation automatically.
    fn commit_cancellation(&mut self, sql: &str, parameters: &[Value]) -> Result<Value, Error>;
}

pub struct Write {
    id: String,
    tenant: String,
    now: Timestamp,
    parameters: Vec<Value>,
}
pub enum Outcome<E> {
    Missing,
    NotCancelable,
    Cancelled {
        task: AgentTask,
        publication: Result<(), E>,
    },
}
impl Write {
    pub fn prepare(id: &str, tenant: &str, now: &Timestamp) -> Result<Self, Error> {
        if id.is_empty() || tenant.is_empty() || id.contains('\0') || tenant.contains('\0') {
            return Err(Error::InvalidScope);
        }
        let timestamp = ProtoTimestamp::from_stored(now).map_err(|_| Error::InvalidScope)?;
        Ok(Self {
            id: id.into(),
            tenant: tenant.into(),
            now: now.clone(),
            parameters: vec![
                Value::String(id.into()),
                Value::String(tenant.into()),
                Value::String(timestamp.as_str().into()),
            ],
        })
    }
    /// Publication failure is returned alongside the committed task, not as a
    /// write failure. The consumed write is never automatically retried.
    pub fn commit<D: Database, E>(
        self,
        database: &mut D,
        publish: impl FnOnce(&AgentTask) -> Result<(), E>,
    ) -> Result<Outcome<E>, Error> {
        let result = database.commit_cancellation(CANCEL_SQL, &self.parameters)?;
        let Value::Object(row) = result else {
            return Err(Error::InvalidResult);
        };
        if row.len() != 2 {
            return Err(Error::InvalidResult);
        }
        let Some(Value::String(outcome)) = row.get("outcome") else {
            return Err(Error::InvalidResult);
        };
        match outcome.as_str() {
            "missing" if row.get("task") == Some(&Value::Null) => Ok(Outcome::Missing),
            "not_cancelable" if row.get("task") == Some(&Value::Null) => Ok(Outcome::NotCancelable),
            "cancelled" => {
                let Some(Value::Object(task)) = row.get("task") else {
                    return Err(Error::InvalidResult);
                };
                for (key, expected) in [
                    ("id", self.id.as_str()),
                    ("tenant_id", self.tenant.as_str()),
                    ("status", "cancelled"),
                ] {
                    if task.get(key) != Some(&Value::String(expected.into())) {
                        return Err(Error::InvalidResult);
                    }
                }
                for key in ["completed_at", "updated_at"] {
                    let timestamp =
                        Timestamp::from_value(task.get(key).ok_or(Error::InvalidResult)?)
                            .map_err(|_| Error::InvalidResult)?;
                    if timestamp.elapsed_utc_micros(&self.now) != 0 {
                        return Err(Error::InvalidResult);
                    }
                }
                Timestamp::from_value(task.get("created_at").ok_or(Error::InvalidResult)?)
                    .map_err(|_| Error::InvalidResult)?;
                let task =
                    AgentTask::from_row(task, &self.now).map_err(|_| Error::InvalidResult)?;
                let publication = publish(&task);
                Ok(Outcome::Cancelled { task, publication })
            }
            _ => Err(Error::InvalidResult),
        }
    }
}
