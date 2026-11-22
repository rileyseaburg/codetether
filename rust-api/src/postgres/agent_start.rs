//! Cross-process startup reservation. The dedicated transaction locks the
//! workspace and requested port until startup is published or abandoned.
use super::{Session, Transaction};
use crate::conversations::access::WorkspaceBinding;
use std::{path::Path, time::Duration};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    Unavailable,
    Busy,
    WrongTarget,
    AlreadyRunning,
    InvalidResult,
    OutcomeUnknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchError {
    InvalidReservation,
    Process(crate::conversations::agent_process::Error),
    Persistence(Error),
}
pub struct Database {
    connection: Session,
}
pub struct Reservation {
    connection: Session,
    workspace: String,
    tenant: String,
    path: String,
    port: u16,
}
impl Database {
    pub fn connect(
        path: &Path,
        user: &str,
        database: &str,
        timeout: Duration,
    ) -> Result<Self, Error> {
        Ok(Self {
            connection: Session::connect(path, user, database, timeout)
                .map_err(|_| Error::Unavailable)?,
        })
    }
    pub fn reserve(
        mut self,
        workspace: &WorkspaceBinding,
        port: u16,
    ) -> Result<Reservation, Error> {
        if !workspace.may_write() || port == 0 {
            return Err(Error::Forbidden);
        }
        let result = self
            .connection
            .query("BEGIN", &[])
            .map_err(|_| Error::Unavailable)?;
        if result.command != "BEGIN" || result.transaction != Transaction::InTransaction {
            return Err(Error::InvalidResult);
        }
        let result = self.connection.query("SELECT id, path, worker_id, agent_port::text FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR UPDATE NOWAIT", &[Some(workspace.id()), Some(workspace.tenant_id())]).map_err(|error| match error {
            super::Error::Server(code) if code == *b"55P03" => Error::Busy,
            _ => Error::Unavailable,
        })?;
        if result.transaction != Transaction::InTransaction {
            return Err(Error::InvalidResult);
        }
        let [row] = result.rows.as_slice() else {
            return Err(Error::Forbidden);
        };
        let [Some(id), Some(path), worker, existing] = row.as_slice() else {
            return Err(Error::InvalidResult);
        };
        if id != workspace.id() || path != workspace.path() || worker.is_some() {
            return Err(Error::WrongTarget);
        }
        if existing.as_deref().is_some_and(|value| value != "0") {
            return Err(Error::AlreadyRunning);
        }
        // Separate advisory namespace from migrations. Never wait while holding
        // a workspace row: contenders return Busy and release their transaction.
        let port_text = port.to_string();
        let lock = self
            .connection
            .query(
                "SELECT pg_try_advisory_xact_lock(1129268293, $1::integer + 100000)::text",
                &[Some(&port_text)],
            )
            .map_err(|_| Error::Unavailable)?;
        if lock.transaction != Transaction::InTransaction {
            return Err(Error::InvalidResult);
        }
        match lock.rows.as_slice() {
            [row] if row.as_slice() == [Some("true".into())] => (),
            [row] if row.as_slice() == [Some("false".into())] => return Err(Error::Busy),
            _ => return Err(Error::InvalidResult),
        }
        let used = self.connection.query("SELECT EXISTS(SELECT 1 FROM workspaces WHERE agent_port=$1::integer AND id<>$2)::text", &[Some(&port_text), Some(workspace.id())]).map_err(|_| Error::Unavailable)?;
        if used.transaction != Transaction::InTransaction {
            return Err(Error::InvalidResult);
        }
        match used.rows.as_slice() {
            [row] if row.as_slice() == [Some("false".into())] => (),
            [row] if row.as_slice() == [Some("true".into())] => return Err(Error::Busy),
            _ => return Err(Error::InvalidResult),
        }
        Ok(Reservation {
            connection: self.connection,
            workspace: workspace.id().into(),
            tenant: workspace.tenant_id().into(),
            path: workspace.path().into(),
            port,
        })
    }
}
impl Reservation {
    /// Keep both database locks across child startup. A failed publication drops
    /// and stops the new child; uncertain commits remain explicit to the caller.
    /// The returned owner must be retained and its eventual exit reconciled with
    /// the workspace row before permitting another start.
    pub fn launch(
        self,
        workspace: &WorkspaceBinding,
        config: &crate::conversations::agent_process::Config,
    ) -> Result<crate::conversations::agent_process::Running, LaunchError> {
        if config.port != self.port
            || workspace.id() != self.workspace
            || workspace.tenant_id() != self.tenant
            || workspace.path() != self.path
        {
            return Err(LaunchError::InvalidReservation);
        }
        let mut running = config.start(workspace).map_err(LaunchError::Process)?;
        if running.status().map_err(LaunchError::Process)?.is_some() {
            return Err(LaunchError::Process(
                crate::conversations::agent_process::Error::Exited,
            ));
        }
        self.publish().map_err(LaunchError::Persistence)?;
        Ok(running)
    }
    pub fn port(&self) -> u16 {
        self.port
    }
    /// Call only after the owned child reports readiness. Dropping before this
    /// call rolls back and releases locks. An uncertain commit must be reconciled,
    /// never retried by starting another process.
    pub fn publish(mut self) -> Result<(), Error> {
        let port = self.port.to_string();
        let result = self.connection.query("UPDATE workspaces SET agent_port=$1::integer, status='running', updated_at=NOW() WHERE id=$2 AND tenant_id=$3 AND path=$4 AND worker_id IS NULL AND (agent_port IS NULL OR agent_port=0) RETURNING id", &[Some(&port), Some(&self.workspace), Some(&self.tenant), Some(&self.path)]).map_err(|_| Error::Unavailable)?;
        if result.transaction != Transaction::InTransaction
            || result.command != "UPDATE 1"
            || result.rows != vec![vec![Some(self.workspace)]]
        {
            return Err(Error::InvalidResult);
        }
        let result = self
            .connection
            .query("COMMIT", &[])
            .map_err(|_| Error::OutcomeUnknown)?;
        if result.command != "COMMIT" || result.transaction != Transaction::Idle {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}
