//! Bounded task polling. The supervisor never waits for the polling thread
//! when stopping; one in-flight request can finish under its own timeout.
use super::{TaskStatus, config::Config};
use crate::{
    http::{self, client::LocalClient},
    json::{self, Value},
};
use std::{
    net::{IpAddr, SocketAddr},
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
    address: SocketAddr,
    path: String,
}
impl LocalStatusSource {
    /// Supports only the native client's literal loopback HTTP transport.
    /// HTTPS and remote hosts are rejected; there is no downgrade or fallback.
    pub fn new(config: Config) -> Result<Self, &'static str> {
        let rest = config
            .server
            .strip_prefix("http://")
            .ok_or("job_transport_unavailable")?;
        let (authority, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        let address = authority
            .parse::<SocketAddr>()
            .or_else(|_| {
                authority
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<IpAddr>()
                    .map(|ip| SocketAddr::new(ip, 80))
            })
            .map_err(|_| "job_transport_unavailable")?;
        if !address.ip().is_loopback() {
            return Err("job_transport_unavailable");
        }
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
            address,
            path,
        })
    }
}
impl StatusSource for LocalStatusSource {
    fn read(&mut self, timeout: Duration) -> Observation {
        let token = self.config.bearer().map_err(|_| PollError::Credential)?;
        let response = LocalClient::new(self.address, timeout)
            .map_err(|_| PollError::Transport)?
            .with_bearer(&token)
            .map_err(|_| PollError::Credential)?
            .get_json(&self.path)
            .map_err(|error| match error {
                http::Error::PayloadTooLarge => PollError::ResponseTooLarge,
                _ => PollError::Transport,
            })?;
        if response.status != 200 {
            return Err(PollError::Http(response.status));
        }
        decode_status(&response.body, &self.config.task_id)
    }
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
