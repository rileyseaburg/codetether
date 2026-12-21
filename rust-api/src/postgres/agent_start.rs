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
    generation: String,
}
pub struct Managed {
    pub(super) prompts: std::sync::Arc<()>,
    process: crate::conversations::agent_process::Running,
    owner: Option<Reservation>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopError {
    Process(crate::conversations::agent_process::Error),
    Persistence(Error),
}
impl Managed {
    // Only a live prompt holds a second strong reference. Never act on a
    // historical workspace session pointer, port, or registry heartbeat.
    pub(super) fn stop_requested(&mut self) -> Result<bool, Error> {
        if std::sync::Arc::strong_count(&self.prompts) == 1 {
            return Ok(false);
        }
        let owner = self.owner.as_mut().ok_or(Error::Unavailable)?;
        let result = owner
            .connection
            .query(
                "SELECT t.id FROM tenants t JOIN workspaces w ON w.tenant_id=t.id
             WHERE t.id=$1 AND t.sessions_stopped AND w.id=$2 AND w.agent_generation=$3::uuid
               AND w.worker_id IS NULL",
                &[
                    Some(&owner.tenant),
                    Some(&owner.workspace),
                    Some(&owner.generation),
                ],
            )
            .map_err(|_| Error::Unavailable)?;
        Ok(result.transaction == Transaction::Idle
            && result.rows == vec![vec![Some(owner.tenant.clone())]]
            && std::sync::Arc::strong_count(&self.prompts) > 1)
    }
    pub fn port(&self) -> u16 {
        self.process.port()
    }
    pub fn status(
        &mut self,
    ) -> Result<Option<std::process::ExitStatus>, crate::conversations::agent_process::Error> {
        self.process.status()
    }
    /// Stop/reap before clearing state. A failed database cleanup is reported,
    /// never silently retried by Drop after an uncertain commit.
    pub fn stop(&mut self) -> Result<bool, StopError> {
        self.process.stop().map_err(StopError::Process)?;
        match self.owner.take() {
            Some(owner) => owner.clear().map_err(StopError::Persistence),
            None => Ok(false),
        }
    }
}
impl Drop for Managed {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
impl Database {
    pub fn from_config(config: &super::usage::Config) -> Result<Self, Error> {
        Ok(Self {
            connection: config.connect().map_err(|_| Error::Unavailable)?,
        })
    }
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
            generation: crate::ids::Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated(),
        })
    }
}
impl Reservation {
    /// Keep both database locks across child startup. A failed publication drops
    /// and stops the new child; uncertain commits remain explicit to the caller.
    /// Retain the returned owner while serving. Stop/drop clears only its own
    /// startup generation; callers should also stop it after observing an exit.
    pub fn launch(
        mut self,
        workspace: &WorkspaceBinding,
        config: &crate::conversations::agent_process::Config,
    ) -> Result<Managed, LaunchError> {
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
        self.commit_publication()
            .map_err(LaunchError::Persistence)?;
        Ok(Managed {
            prompts: std::sync::Arc::new(()),
            process: running,
            owner: Some(self),
        })
    }
    pub fn port(&self) -> u16 {
        self.port
    }
    /// Call only after the owned child reports readiness. Dropping before this
    /// call rolls back and releases locks. An uncertain commit must be reconciled,
    /// never retried by starting another process.
    pub fn publish(mut self) -> Result<(), Error> {
        self.commit_publication()
    }
    fn commit_publication(&mut self) -> Result<(), Error> {
        let port = self.port.to_string();
        let result = self.connection.query("UPDATE workspaces SET agent_port=$1::integer, status='running', agent_generation=$5::uuid, updated_at=NOW() WHERE id=$2 AND tenant_id=$3 AND path=$4 AND worker_id IS NULL AND (agent_port IS NULL OR agent_port=0) RETURNING id", &[Some(&port), Some(&self.workspace), Some(&self.tenant), Some(&self.path), Some(&self.generation)]).map_err(|_| Error::Unavailable)?;
        if result.transaction != Transaction::InTransaction
            || result.command != "UPDATE 1"
            || result.rows != vec![vec![Some(self.workspace.clone())]]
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
    fn clear(mut self) -> Result<bool, Error> {
        let begin = self
            .connection
            .query("BEGIN", &[])
            .map_err(|_| Error::Unavailable)?;
        if begin.command != "BEGIN" || begin.transaction != Transaction::InTransaction {
            return Err(Error::InvalidResult);
        }
        let port = self.port.to_string();
        let result = self.connection.query("UPDATE workspaces SET agent_port=NULL, agent_generation=NULL, status='stopped', updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND path=$3 AND agent_port=$4::integer AND agent_generation=$5::uuid AND worker_id IS NULL RETURNING id", &[Some(&self.workspace), Some(&self.tenant), Some(&self.path), Some(&port), Some(&self.generation)]).map_err(|_| Error::Unavailable)?;
        if result.transaction != Transaction::InTransaction {
            return Err(Error::InvalidResult);
        }
        let cleared = if result.command == "UPDATE 0" && result.rows.is_empty() {
            false
        } else if result.command == "UPDATE 1"
            && result.rows == vec![vec![Some(self.workspace.clone())]]
        {
            true
        } else {
            return Err(Error::InvalidResult);
        };
        let commit = self
            .connection
            .query("COMMIT", &[])
            .map_err(|_| Error::OutcomeUnknown)?;
        if commit.command != "COMMIT" || commit.transaction != Transaction::Idle {
            return Err(Error::OutcomeUnknown);
        }
        Ok(cleared)
    }
}
