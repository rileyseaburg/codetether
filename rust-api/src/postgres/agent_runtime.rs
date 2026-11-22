//! Explicit local-agent runtime configuration and on-demand startup.
use super::{agent_monitor, agent_registry, agent_start};
use crate::conversations::{access::WorkspaceBinding, agent_process, local_agent::LocalAgent};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};
pub struct Config {
    pub executable: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub bearer: String,
    pub first_port: u16,
    pub last_port: u16,
    pub database_socket: PathBuf,
    pub database_user: String,
    pub database_name: String,
    pub startup_timeout: Duration,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfig,
    Monitor(agent_monitor::Error),
    Database(agent_start::Error),
    Registry(agent_registry::Error),
    PortsBusy,
}
pub struct Runtime {
    // Stop/join the monitor before dropping the last registry owner.
    monitor: agent_monitor::Monitor,
    registry: Arc<agent_registry::Registry>,
    config: Config,
}
impl Runtime {
    pub fn new(config: Config) -> Result<Self, Error> {
        if config.first_port == 0
            || config.last_port < config.first_port
            || u32::from(config.last_port) - u32::from(config.first_port) >= 1024
            || !config.database_socket.is_absolute()
            || config.database_user.is_empty()
            || config.database_name.is_empty()
            || !config.executable.is_absolute()
            || !config.executable.is_file()
            || config.startup_timeout.is_zero()
            || config.startup_timeout > Duration::from_secs(60)
        {
            return Err(Error::InvalidConfig);
        }
        client(&config, config.first_port)?;
        let registry = Arc::new(agent_registry::Registry::default());
        let monitor = agent_monitor::Monitor::start(&registry, Duration::from_secs(1))
            .map_err(Error::Monitor)?;
        Ok(Self {
            monitor,
            registry,
            config,
        })
    }
    pub fn start(&self, workspace: &WorkspaceBinding) -> Result<LocalAgent, Error> {
        if !workspace.may_write() {
            return Err(Error::Registry(agent_registry::Error::Forbidden));
        }
        for port in self.config.first_port..=self.config.last_port {
            let database = agent_start::Database::connect(
                &self.config.database_socket,
                &self.config.database_user,
                &self.config.database_name,
                Duration::from_secs(60),
            )
            .map_err(Error::Database)?;
            let process = agent_process::Config {
                executable: self.config.executable.clone(),
                environment: self.config.environment.clone(),
                bearer: self.config.bearer.clone(),
                port,
                startup_timeout: self.config.startup_timeout,
            };
            match self.registry.start(database, workspace, &process) {
                Ok(port) => return self.agent(port),
                // Only pre-launch contention permits trying another port.
                Err(agent_registry::Error::Reservation(agent_start::Error::Busy))
                | Err(agent_registry::Error::Launch(agent_start::LaunchError::Process(
                    agent_process::Error::PortBusy,
                ))) => continue,
                Err(error) => return Err(Error::Registry(error)),
            }
        }
        Err(Error::PortsBusy)
    }
    pub fn agent(&self, port: u16) -> Result<LocalAgent, Error> {
        client(&self.config, port)
    }
    pub fn stop(&self, workspace: &WorkspaceBinding) -> Result<Option<bool>, Error> {
        self.registry.stop(workspace).map_err(Error::Registry)
    }
    pub fn status(&self) -> Result<agent_monitor::Status, Error> {
        self.monitor.status().map_err(Error::Monitor)
    }
}
fn client(config: &Config, port: u16) -> Result<LocalAgent, Error> {
    if port == 0 {
        return Err(Error::InvalidConfig);
    }
    LocalAgent::new(([127, 0, 0, 1], port).into(), Duration::from_secs(30))
        .and_then(|agent| agent.with_bearer(&config.bearer))
        .map_err(|_| Error::InvalidConfig)
}
