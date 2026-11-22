//! Owned local agent process. Runtime configuration supplies the executable,
//! port, environment and service credential; request bodies supply none of them.
use super::access::WorkspaceBinding;
use crate::http::client::LocalClient;
use std::{
    collections::BTreeMap,
    net::{SocketAddr, TcpListener},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub struct Config {
    pub executable: PathBuf,
    pub port: u16,
    pub environment: BTreeMap<String, String>,
    pub bearer: String,
    pub startup_timeout: Duration,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    InvalidConfig,
    InvalidWorkspace,
    PortBusy,
    Spawn,
    Exited,
    Timeout,
    Process,
}
/// Dropping this owner stops and reaps the direct child. There is no automatic
/// restart, detached launch, shell expansion, or adoption of an existing server.
pub struct Running {
    child: Child,
    port: u16,
}
impl Running {
    pub fn port(&self) -> u16 {
        self.port
    }
    pub fn status(&mut self) -> Result<Option<ExitStatus>, Error> {
        self.child.try_wait().map_err(|_| Error::Process)
    }
    pub fn stop(&mut self) -> Result<(), Error> {
        if self.status()?.is_none() {
            self.child.kill().map_err(|_| Error::Process)?;
        }
        self.child.wait().map_err(|_| Error::Process)?;
        Ok(())
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
impl Config {
    /// Caller must serialize starts for this workspace/port across API instances.
    /// The command's health endpoint signals readiness; it is not identity proof.
    pub fn start(&self, workspace: &WorkspaceBinding) -> Result<Running, Error> {
        if !workspace.may_write() {
            return Err(Error::Forbidden);
        }
        if !self.executable.is_absolute()
            || !self.executable.is_file()
            || self.port == 0
            || self.startup_timeout.is_zero()
            || self.startup_timeout > Duration::from_secs(60)
            || self.environment.iter().any(|(key, value)| {
                key.is_empty() || key.contains(['=', '\0']) || value.contains('\0')
            })
        {
            return Err(Error::InvalidConfig);
        }
        let address = SocketAddr::from(([127, 0, 0, 1], self.port));
        LocalClient::new(address, Duration::from_millis(200))
            .and_then(|client| client.with_bearer(&self.bearer))
            .map_err(|_| Error::InvalidConfig)?;
        let directory = PathBuf::from(workspace.path());
        if !directory.is_absolute() || !directory.is_dir() {
            return Err(Error::InvalidWorkspace);
        }
        // Detect an already occupied port before spawning. The runtime still owns
        // allocation; this preflight is not an atomic socket transfer to the child.
        let reservation = TcpListener::bind(address).map_err(|_| Error::PortBusy)?;
        drop(reservation);
        let child = Command::new(&self.executable)
            .args([
                "serve",
                "--hostname",
                "127.0.0.1",
                "--port",
                &self.port.to_string(),
            ])
            .current_dir(directory)
            .env_clear()
            .envs(&self.environment)
            .env("CODETETHER_AUTH_TOKEN", &self.bearer)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Spawn)?;
        let mut running = Running {
            child,
            port: self.port,
        };
        let deadline = Instant::now() + self.startup_timeout;
        loop {
            if running.status()?.is_some() {
                return Err(Error::Exited);
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
                .ok_or(Error::Timeout)?;
            let client = LocalClient::new(address, remaining.min(Duration::from_millis(200)))
                .map_err(|_| Error::InvalidConfig)?;
            if client
                .get_json("/health")
                .is_ok_and(|response| response.status == 200)
            {
                if running.status()?.is_some() {
                    return Err(Error::Exited);
                }
                return Ok(running);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(25)));
        }
    }
}
