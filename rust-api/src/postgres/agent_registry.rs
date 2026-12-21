//! In-process ownership of launched local agents, backed by database startup
//! reservations. Dropping the registry stops and cleans up all owned agents.
use super::agent_start::{Database, Error as DatabaseError, LaunchError, Managed, StopError};
use crate::conversations::{access::WorkspaceBinding, agent_process};
use std::{collections::BTreeMap, sync::Mutex};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    Unavailable,
    AlreadyRunning,
    Process(agent_process::Error),
    Reservation(DatabaseError),
    Launch(LaunchError),
    Stop(StopError),
}
#[derive(Default)]
pub struct Registry {
    agents: Mutex<BTreeMap<(String, String), Managed>>,
}
pub struct Reaped {
    pub tenant: String,
    pub workspace: String,
    pub result: Result<bool, Error>,
}
impl Registry {
    pub(super) fn prompt_tracker(
        &self,
        workspace: &WorkspaceBinding,
        port: u16,
    ) -> Result<Option<std::sync::Weak<()>>, Error> {
        let agents = self.agents.lock().map_err(|_| Error::Unavailable)?;
        let key = (workspace.tenant_id().into(), workspace.id().into());
        Ok(agents
            .get(&key)
            .filter(|agent| agent.port() == port)
            .map(|agent| std::sync::Arc::downgrade(&agent.prompts)))
    }
    /// One registry serializes local start/stop operations. Database reservations
    /// separately serialize competing API instances. No launch is retried here.
    pub fn start(
        &self,
        database: Database,
        workspace: &WorkspaceBinding,
        config: &agent_process::Config,
    ) -> Result<u16, Error> {
        if !workspace.may_write() {
            return Err(Error::Forbidden);
        }
        let key = (workspace.tenant_id().into(), workspace.id().into());
        let mut agents = self.agents.lock().map_err(|_| Error::Unavailable)?;
        if let Some(existing) = agents.get_mut(&key) {
            if existing.status().map_err(Error::Process)?.is_none() {
                return Err(Error::AlreadyRunning);
            }
            let mut exited = agents.remove(&key).expect("owned entry checked");
            exited.stop().map_err(Error::Stop)?;
        }
        let reservation = database
            .reserve(workspace, config.port)
            .map_err(Error::Reservation)?;
        let running = reservation
            .launch(workspace, config)
            .map_err(Error::Launch)?;
        let port = running.port();
        agents.insert(key, running);
        Ok(port)
    }
    /// None means this registry does not own the process. Some(false) means
    /// it stopped its child but the database record had already changed owners.
    pub fn stop(&self, workspace: &WorkspaceBinding) -> Result<Option<bool>, Error> {
        if !workspace.may_write() {
            return Err(Error::Forbidden);
        }
        let mut agents = self.agents.lock().map_err(|_| Error::Unavailable)?;
        let key = (workspace.tenant_id().into(), workspace.id().into());
        let Some(mut agent) = agents.remove(&key) else {
            return Ok(None);
        };
        agent.stop().map(Some).map_err(Error::Stop)
    }
    /// Poll only processes owned by this registry. Never inspect or kill a PID
    /// recovered from the database. Failures are returned to the runtime monitor.
    pub fn reap_exited(&self) -> Result<Vec<Reaped>, Error> {
        let mut agents = self.agents.lock().map_err(|_| Error::Unavailable)?;
        let mut reports = Vec::new();
        let mut exited = Vec::new();
        for (key, agent) in agents.iter_mut() {
            match agent.status() {
                Ok(Some(_)) => exited.push(key.clone()),
                Ok(None) => match agent.stop_requested() {
                    Ok(true) => exited.push(key.clone()),
                    Ok(false) => (),
                    Err(_) => reports.push(Reaped {
                        tenant: key.0.clone(),
                        workspace: key.1.clone(),
                        result: Err(Error::Unavailable),
                    }),
                },
                Err(error) => reports.push(Reaped {
                    tenant: key.0.clone(),
                    workspace: key.1.clone(),
                    result: Err(Error::Process(error)),
                }),
            }
        }
        for key in exited {
            let mut agent = agents
                .remove(&key)
                .expect("exited owner retained under lock");
            reports.push(Reaped {
                tenant: key.0,
                workspace: key.1,
                result: agent.stop().map_err(Error::Stop),
            });
        }
        Ok(reports)
    }
}
