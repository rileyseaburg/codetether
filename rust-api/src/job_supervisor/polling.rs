//! Bounded task polling. The supervisor never waits for the polling thread
//! when stopping; one in-flight request can finish under its own timeout.
use super::{TaskStatus, config::Config};
use crate::{
    http::{self, client::LocalClient},
    json::{self, Value},
};
use std::{
    net::{SocketAddr, ToSocketAddrs},
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollError {
    Transport,
    Credential,
    Http(u16),
    ResponseTooLarge,
    ResponseInvalid,
    IdentityInvalid,
    StatusInvalid,
}
impl PollError {
    pub fn diagnostic(self) -> &'static str {
        match self {
            Self::Transport => "task_poll_transport_error",
            Self::Credential => "task_poll_credential_error",
            Self::Http(_) => "task_poll_http_error",
            Self::ResponseTooLarge => "task_poll_response_too_large",
            Self::ResponseInvalid => "task_poll_response_invalid",
            Self::IdentityInvalid => "task_poll_identity_invalid",
            Self::StatusInvalid => "task_poll_status_invalid",
        }
    }
}
pub type Observation = Result<TaskStatus, PollError>;

/// Deliberately use the native JSON parser's 1 MiB limit. Responses containing
/// ambiguous keys or invalid UTF-8 never establish task completion.
pub fn decode_status(body: &[u8], task_id: &str) -> Observation {
    if body.len() > 1024 * 1024 {
        return Err(PollError::ResponseTooLarge);
    }
    let text = std::str::from_utf8(body).map_err(|_| PollError::ResponseInvalid)?;
    let value = json::parse(text).map_err(|_| PollError::ResponseInvalid)?;
    let Value::Object(fields) = value else {
        return Err(PollError::IdentityInvalid);
    };
    if fields.get("id") != Some(&Value::String(task_id.into())) {
        return Err(PollError::IdentityInvalid);
    }
    let Some(Value::String(status)) = fields.get("status") else {
        return Err(PollError::StatusInvalid);
    };
    TaskStatus::parse(status).ok_or(PollError::StatusInvalid)
}

/// Implementations must honor the supplied whole-request timeout. Poller uses
/// only one thread and never issues overlapping requests to this source.
pub trait StatusSource: Send + 'static {
    fn read(&mut self, timeout: Duration) -> Observation;
}

pub struct LocalStatusSource {
    config: Config,
    addresses: Vec<SocketAddr>,
    host: String,
    path: String,
}
impl LocalStatusSource {
    /// Direct configured HTTP, or an explicit loopback TLS gateway for HTTPS.
    /// DNS resolves once before starting the worker, under a bounded wait.
    pub fn new(config: Config) -> Result<Self, &'static str> {
        let (secure, rest) = if let Some(rest) = config.server.strip_prefix("http://") {
            (false, rest)
        } else if let Some(rest) = config.server.strip_prefix("https://") {
            (true, rest)
        } else {
            return Err("job_transport_unavailable");
        };
        let (authority, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        let addresses = if let Some(gateway) = config.poll_gateway {
            if !gateway.ip().is_loopback() || gateway.port() == 0 {
                return Err("job_transport_unavailable");
            }
            vec![gateway]
        } else {
            if secure {
                return Err("job_transport_unavailable");
            }
            resolve(authority, config.deadline.min(Duration::from_secs(10)))?
        };
        let host = authority.to_owned();
        let prefix = if prefix.is_empty() {
            String::new()
        } else {
            format!("/{prefix}")
        };
        let task: String = config
            .task_id
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    char::from(b).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        let path = format!("{prefix}/v1/agent/tasks/{task}");
        Ok(Self {
            config,
            addresses,
            host,
            path,
        })
    }
}
impl StatusSource for LocalStatusSource {
    fn read(&mut self, timeout: Duration) -> Observation {
        let token = self.config.bearer().map_err(|_| PollError::Credential)?;
        let start = Instant::now();
        let mut response = None;
        for address in &self.addresses {
            let Some(remaining) = timeout
                .checked_sub(start.elapsed())
                .filter(|t| !t.is_zero())
            else {
                break;
            };
            match LocalClient::configured_http(*address, &self.host, remaining)
                .map_err(|_| PollError::Transport)?
                .with_bearer(&token)
                .map_err(|_| PollError::Credential)?
                .get_json(&self.path)
            {
                Ok(found) => {
                    response = Some(found);
                    break;
                }
                Err(http::Error::PayloadTooLarge) => return Err(PollError::ResponseTooLarge),
                Err(_) => (),
            }
        }
        let response = response.ok_or(PollError::Transport)?;
        if response.status != 200 {
            return Err(PollError::Http(response.status));
        }
        decode_status(&response.body, &self.config.task_id)
    }
}

fn resolve(authority: &str, timeout: Duration) -> Result<Vec<SocketAddr>, &'static str> {
    let input = if authority.parse::<SocketAddr>().is_ok() {
        authority.to_owned()
    } else if authority.starts_with('[') {
        format!("{authority}:80")
    } else if authority.contains(':') {
        authority.to_owned()
    } else {
        format!("{authority}:80")
    };
    let (send, receive) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("job-api-resolve".into())
        .spawn(move || {
            let result = input
                .to_socket_addrs()
                .map(|addresses| addresses.take(16).collect::<Vec<_>>());
            let _ = send.send(result);
        })
        .map_err(|_| "job_transport_unavailable")?;
    let addresses = receive
        .recv_timeout(timeout)
        .map_err(|_| "job_transport_unavailable")?
        .map_err(|_| "job_transport_unavailable")?;
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|a| a.port() == 0 || a.ip().is_unspecified() || a.ip().is_multicast())
    {
        return Err("job_transport_unavailable");
    }
    Ok(addresses)
}

pub struct Poller {
    observations: Receiver<Observation>,
    stop: SyncSender<()>,
}
impl Poller {
    pub fn start(mut source: impl StatusSource, deadline: Instant) -> Result<Self, &'static str> {
        let (sender, observations) = mpsc::sync_channel(1);
        let (stop, stopped) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("job-task-poll".into())
            .spawn(move || {
                loop {
                    if stopped.try_recv().is_ok() {
                        return;
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return;
                    }
                    let result = source.read(remaining.min(Duration::from_secs(10)));
                    if Instant::now() >= deadline || stopped.try_recv().is_ok() {
                        return;
                    }
                    match sender.try_send(result) {
                        Ok(()) | Err(TrySendError::Full(_)) => {}
                        Err(TrySendError::Disconnected(_)) => return,
                    }
                    let delay = Duration::from_secs(2)
                        .min(deadline.saturating_duration_since(Instant::now()));
                    match stopped.recv_timeout(delay) {
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        _ => return,
                    }
                }
            })
            .map_err(|_| "job_poller_start_failed")?;
        Ok(Self { observations, stop })
    }

    /// Callers must recheck termination and the Job deadline after receiving.
    pub fn next(&self, timeout: Duration) -> Option<Observation> {
        self.observations.recv_timeout(timeout).ok()
    }
}
impl Drop for Poller {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
    }
}
