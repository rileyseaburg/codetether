//! Dedicated native PostgreSQL connection for startup schema migration.
use super::{Session as Connection, Transaction};
use crate::migrations::{Error, Migration, Session};
use std::{collections::BTreeSet, path::Path, time::Duration};

pub struct Database {
    connection: Option<Connection>,
    locked: bool,
}
impl Database {
    pub fn connect_password(
        path: &Path, user: &str, database: &str, password: &str, timeout: Duration,
    ) -> Result<Self, Error> {
        Ok(Self {
            connection: Some(Connection::connect_password(path, user, database, password, timeout)
                .map_err(|_| Error::SessionUnavailable)?),
            locked: false,
        })
    }
    pub fn connect_tcp_password(
        address: std::net::SocketAddr, user: &str, database: &str, password: &str, timeout: Duration,
    ) -> Result<Self, Error> {
        Ok(Self {
            connection: Some(Connection::connect_tcp_password(address, user, database, password, timeout)
                .map_err(|_| Error::SessionUnavailable)?),
            locked: false,
        })
    }
    pub fn connect(
        path: &Path,
        user: &str,
        database: &str,
        timeout: Duration,
    ) -> Result<Self, Error> {
        Ok(Self {
            connection: Some(
                Connection::connect(path, user, database, timeout)
                    .map_err(|_| Error::SessionUnavailable)?,
            ),
            locked: false,
        })
    }
    pub fn connect_tcp(
        address: std::net::SocketAddr,
        user: &str,
        database: &str,
        timeout: Duration,
    ) -> Result<Self, Error> {
        Ok(Self {
            connection: Some(Connection::connect_tcp(address, user, database, timeout)
                .map_err(|_| Error::SessionUnavailable)?),
            locked: false,
        })
    }
    fn access<T>(
        &mut self,
        action: impl FnOnce(&mut Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if !self.locked {
            return Err(Error::SessionUnavailable);
        }
        let result = action(self.connection.as_mut().ok_or(Error::SessionUnavailable)?);
        if result.is_err() {
            // Closing rolls back an open transaction and releases the session lock.
            self.connection.take();
            self.locked = false;
        }
        result
    }
    fn transaction(&mut self, sql: &str, name: Option<&str>) -> Result<(), Error> {
        self.access(|connection| {
            let begin = connection.query("BEGIN", &[]).map_err(|_| Error::MigrationFailed)?;
            if begin.command != "BEGIN" || begin.transaction != Transaction::InTransaction {
                return Err(Error::MigrationFailed);
            }
            if connection.batch(sql).map_err(|_| Error::MigrationFailed)? != Transaction::InTransaction {
                return Err(Error::MigrationFailed);
            }
            if let Some(name) = name {
                let result = connection.query(
                    "INSERT INTO schema_migrations (migration_name) VALUES ($1) ON CONFLICT (migration_name) DO NOTHING",
                    &[Some(name)],
                ).map_err(|_| Error::MigrationFailed)?;
                if result.transaction != Transaction::InTransaction || !result.command.starts_with("INSERT ") {
                    return Err(Error::MigrationFailed);
                }
            }
            let commit = connection.query("COMMIT", &[]).map_err(|_| Error::CommitUnknown)?;
            if commit.command != "COMMIT" || commit.transaction != Transaction::Idle {
                return Err(Error::CommitUnknown);
            }
            Ok(())
        })
    }
}
impl Session for Database {
    fn lock(&mut self) -> Result<(), Error> {
        if self.locked {
            return Ok(());
        }
        let result = self
            .connection
            .as_mut()
            .ok_or(Error::SessionUnavailable)?
            .query("SELECT pg_advisory_lock(1129268293, 1)", &[]);
        match result {
            Ok(result) if result.transaction == Transaction::Idle && result.rows.len() == 1 => {
                self.locked = true;
                Ok(())
            }
            _ => {
                self.connection.take();
                Err(Error::SessionUnavailable)
            }
        }
    }
    fn initialize(&mut self, base_schema: &str) -> Result<(), Error> {
        self.transaction(base_schema, None)
    }
    fn applied_names(&mut self) -> Result<BTreeSet<String>, Error> {
        self.access(|connection| {
            let result = connection
                .query(
                    "SELECT migration_name FROM schema_migrations ORDER BY migration_name",
                    &[],
                )
                .map_err(|_| Error::SessionUnavailable)?;
            if result.transaction != Transaction::Idle || result.columns.len() != 1 {
                return Err(Error::SessionUnavailable);
            }
            result
                .rows
                .into_iter()
                .map(|mut row| {
                    if row.len() != 1 {
                        return Err(Error::SessionUnavailable);
                    }
                    row.pop().flatten().ok_or(Error::SessionUnavailable)
                })
                .collect()
        })
    }
    fn apply_atomically(&mut self, migration: &Migration) -> Result<(), Error> {
        self.transaction(&migration.sql, Some(&migration.name))
    }
}
