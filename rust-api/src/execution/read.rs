//! Tenant-scoped execution reads. SQL transport must bind parameters, and each
//! returned row is checked again before it becomes an execution record.
use super::{AgentTask, repository::Error};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
use std::collections::BTreeSet;

pub const GET_SQL: &str = include_str!("../../sql/read_execution.sql");
pub const LIST_SQL: &str = include_str!("../../sql/list_executions.sql");

pub trait Database {
    /// Return each SELECT's JSON object as a row; errors must not become empty
    /// successful results. This interface does not implement a SQL transport.
    fn query_rows(&self, sql: &str, parameters: &[Value]) -> Result<Vec<Object>, Error>;
}

pub struct Reader<'a, D: Database> {
    database: &'a D,
    tenant: String,
}
impl<'a, D: Database> Reader<'a, D> {
    /// Tenant must come from verified identity, never request arguments. This
    /// scope is defense in depth; OPA resource authorization remains mandatory.
    pub fn new(database: &'a D, tenant: &str) -> Result<Self, Error> {
        if tenant.is_empty() || tenant.contains('\0') {
            return Err(Error::InvalidRecord);
        }
        Ok(Self {
            database,
            tenant: tenant.into(),
        })
    }
    pub fn get(&self, id: &str) -> Result<Option<AgentTask>, Error> {
        if id.is_empty() || id.contains('\0') {
            return Err(Error::InvalidRecord);
        }
        let rows = self.database.query_rows(
            GET_SQL,
            &[Value::String(self.tenant.clone()), Value::String(id.into())],
        )?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => {
                let task = self.decode(row)?;
                if task.id() != id {
                    return Err(Error::InvalidRecord);
                }
                Ok(Some(task))
            }
            _ => Err(Error::InvalidRecord),
        }
    }
    pub fn list(&self) -> Result<Vec<AgentTask>, Error> {
        let rows = self
            .database
            .query_rows(LIST_SQL, &[Value::String(self.tenant.clone())])?;
        let mut ids = BTreeSet::new();
        rows.iter()
            .map(|row| {
                let task = self.decode(row)?;
                if !ids.insert(task.id().to_owned()) {
                    return Err(Error::InvalidRecord);
                }
                Ok(task)
            })
            .collect()
    }
    fn decode(&self, row: &Object) -> Result<AgentTask, Error> {
        if row.get("tenant_id") != Some(&Value::String(self.tenant.clone())) {
            return Err(Error::InvalidRecord);
        }
        for key in ["id", "title", "prompt", "status"] {
            if !matches!(row.get(key), Some(Value::String(_))) {
                return Err(Error::InvalidRecord);
            }
        }
        // Do not fabricate a creation time for malformed database results.
        let created = Timestamp::from_value(row.get("created_at").ok_or(Error::InvalidRecord)?)
            .map_err(|_| Error::InvalidRecord)?;
        let task = AgentTask::from_row(row, &created).map_err(|_| Error::InvalidRecord)?;
        if task.id().is_empty() {
            return Err(Error::InvalidRecord);
        }
        Ok(task)
    }
}
