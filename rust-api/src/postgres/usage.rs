//! Native connection for the idempotent usage transaction protocol.
use super::{Session, Transaction};
use crate::{
    billing::usage::{self, Error, sql},
    json::{self, Object, Value},
};
use std::{path::Path, time::Duration};
pub struct Connection {
    session: Option<Session>,
}
impl Connection {
    pub fn connect(
        path: &Path,
        user: &str,
        database: &str,
        timeout: Duration,
    ) -> Result<Self, Error> {
        Ok(Self {
            session: Some(
                Session::connect(path, user, database, timeout).map_err(|_| Error::Unavailable)?,
            ),
        })
    }
}
impl sql::Connection for Connection {
    fn execute(&mut self, statement: &str) -> Result<(), Error> {
        let (command, state) = match statement {
            "BEGIN ISOLATION LEVEL READ COMMITTED" => ("BEGIN", Transaction::InTransaction),
            "COMMIT" => ("COMMIT", Transaction::Idle),
            "ROLLBACK" => ("ROLLBACK", Transaction::Idle),
            _ => return Err(Error::InvalidRequest),
        };
        let result = self
            .session
            .as_mut()
            .ok_or(Error::Unavailable)?
            .query(statement, &[])
            .map_err(|_| Error::Unavailable)
            .and_then(|result| {
                if result.command == command && result.transaction == state {
                    Ok(())
                } else {
                    Err(Error::InvalidReceipt)
                }
            });
        if result.is_err() {
            self.session.take();
        }
        result
    }
    fn query(&mut self, statement: &str, values: &[Value]) -> Result<Vec<Object>, Error> {
        let count = match statement {
            usage::LOCK_SQL | usage::FIND_SQL => 3,
            sql::CHARGE_SQL => 12,
            _ => return Err(Error::InvalidRequest),
        };
        if values.len() != count {
            return Err(Error::InvalidRequest);
        }
        let parameters: Result<Vec<_>, _> = values
            .iter()
            .map(|value| match value {
                Value::Null => Ok(None),
                Value::String(value) => Ok(Some(value.as_str())),
                Value::Number(value) => Ok(Some(value.as_str())),
                _ => Err(Error::InvalidRequest),
            })
            .collect();
        // Only the three constant statements above are wrapped. User input is
        // always a separate bind parameter. JSON preserves database scalar types.
        let query = format!("SELECT to_jsonb(usage_row) FROM ({statement}) AS usage_row");
        let result = self
            .session
            .as_mut()
            .ok_or(Error::Unavailable)?
            .query(&query, &parameters?)
            .map_err(|_| Error::Unavailable)
            .and_then(|result| {
                if result.transaction != Transaction::InTransaction
                    || result.columns.len() != 1
                    || !result.command.starts_with("SELECT ")
                {
                    return Err(Error::InvalidReceipt);
                }
                result
                    .rows
                    .into_iter()
                    .map(|row| {
                        let [Some(value)] = row.as_slice() else {
                            return Err(Error::InvalidReceipt);
                        };
                        match json::parse(value) {
                            Ok(Value::Object(object)) => Ok(object),
                            _ => Err(Error::InvalidReceipt),
                        }
                    })
                    .collect()
            });
        if result.is_err() {
            self.session.take();
        }
        result
    }
    fn discard(&mut self) {
        self.session.take();
    }
}

/// Explicit connection settings; each usage transaction owns a fresh session.
/// A failed or uncertain charge is returned without automatic retry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Unix(std::path::PathBuf),
    Tcp(std::net::SocketAddr),
}
impl Endpoint {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Unix(path) => path.is_absolute(),
            Self::Tcp(address) => address.ip().is_loopback() && address.port()!=0,
        }
    }
}
#[derive(Clone)]
pub struct Password(std::sync::Arc<str>);
impl Password {
    /// Explicit SCRAM credential. Not printable via Debug/Display. Cloning
    /// shares storage; it does not read ambient environment variables.
    pub fn new(value: String) -> Result<Self, super::Error> {
        if !super::scram::valid_password(&value) { return Err(super::Error::InvalidInput); }
        Ok(Self(value.into()))
    }
}
#[derive(Clone)]
pub struct Config {
    pub endpoint: Endpoint,
    pub password: Option<Password>,
    pub user: String,
    pub database: String,
    pub timeout: Duration,
}
impl Config {
    pub fn connect(&self) -> Result<Session, super::Error> {
        if let Some(password) = &self.password {
            return match &self.endpoint {
                Endpoint::Unix(path) => Session::connect_password(path, &self.user, &self.database, &password.0, self.timeout),
                Endpoint::Tcp(address) => Session::connect_tcp_password(*address, &self.user, &self.database, &password.0, self.timeout),
            };
        }
        match &self.endpoint {
            Endpoint::Unix(path) => Session::connect(path, &self.user, &self.database, self.timeout),
            Endpoint::Tcp(address) => Session::connect_tcp(*address, &self.user, &self.database, self.timeout),
        }
    }
    pub fn record(&self, request: &usage::Request) -> Result<usage::Recorded, Error> {
        sql::record(
            Connection { session: Some(self.connect().map_err(|_| Error::Unavailable)?) },
            request,
        )
    }
}
