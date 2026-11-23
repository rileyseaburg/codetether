//! Validated Job settings and bounded, reloadable SPIRE credentials.
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Read,
    net::Ipv6Addr,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const INVALID: &str = "job_configuration_invalid";
const MAX_TOKEN: usize = 4096;
// Linux O_NONBLOCK prevents opening an accidentally configured FIFO from
// waiting for a writer. fstat below then rejects everything but regular files.
const O_NONBLOCK: i32 = 0x800;

#[derive(Clone)]
pub struct Config {
    pub task_id: String,
    pub worker_name: String,
    pub server: String,
    pub poll_gateway: Option<std::net::SocketAddr>,
    pub deadline: Duration,
    pub read_only: bool,
    pub workspace: Option<PathBuf>,
    pub result_path: PathBuf,
    credential: Credential,
}

#[derive(Clone)]
enum Credential {
    Token(String),
    Svid(PathBuf),
}

// Never derive Debug for settings containing a credential.
impl Config {
    pub fn from_env(env: &BTreeMap<String, String>) -> Result<Self, &'static str> {
        let get = |key: &str| env.get(key).map(String::as_str).ok_or(INVALID);
        let task_id = get("JOB_TASK_ID")?;
        let worker_name = get("JOB_WORKER_NAME")?;
        if !identifier(task_id) || !identifier(worker_name) {
            return Err(INVALID);
        }
        let server = get("CODETETHER_SERVER")?.trim_end_matches('/');
        if !valid_server(server) {
            return Err(INVALID);
        }
        let poll_gateway = env
            .get("JOB_API_GATEWAY")
            .map(|value| {
                let address: std::net::SocketAddr = value.parse().map_err(|_| INVALID)?;
                if !address.ip().is_loopback() || address.port() == 0 {
                    return Err(INVALID);
                }
                Ok(address)
            })
            .transpose()?;
        let seconds = env
            .get("JOB_DEADLINE_SECONDS")
            .map_or("3600", String::as_str)
            .parse::<f64>()
            .map_err(|_| INVALID)?;
        let deadline = Duration::try_from_secs_f64(seconds).map_err(|_| INVALID)?;
        if deadline.is_zero() || Instant::now().checked_add(deadline).is_none() {
            return Err(INVALID);
        }
        let mode = env.get("JOB_READ_ONLY").map_or("false", String::as_str);
        let read_only = if mode.eq_ignore_ascii_case("true") {
            true
        } else if mode.eq_ignore_ascii_case("false") {
            false
        } else {
            return Err(INVALID);
        };
        let result_path = PathBuf::from(
            env.get("JOB_RESULT_PATH")
                .map_or("/tmp/job-result.json", String::as_str),
        );
        if !result_path.is_absolute() || result_path.file_name().is_none() {
            return Err(INVALID);
        }
        let workspace = env
            .get("JOB_WORKSPACE_PATH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        if workspace.as_ref().is_some_and(|p| !p.is_absolute()) {
            return Err(INVALID);
        }
        let credential = match env.get("CODETETHER_SVID_PATH").filter(|s| !s.is_empty()) {
            Some(path) => {
                let path = PathBuf::from(path);
                if !path.is_absolute() {
                    return Err(INVALID);
                }
                Credential::Svid(path)
            }
            None => {
                let token = get("CODETETHER_TOKEN")?;
                if !valid_token(token) {
                    return Err(INVALID);
                }
                Credential::Token(token.to_owned())
            }
        };
        Ok(Self {
            task_id: task_id.into(),
            worker_name: worker_name.into(),
            server: server.into(),
            poll_gateway,
            deadline,
            read_only,
            workspace,
            result_path,
            credential,
        })
    }

    /// Read the current SVID on every call. File mode never falls back to an
    /// ambient shared token if the sidecar is missing or its output is invalid.
    pub fn bearer(&self) -> Result<String, &'static str> {
        let Credential::Svid(path) = &self.credential else {
            let Credential::Token(token) = &self.credential else {
                unreachable!()
            };
            return Ok(token.clone());
        };
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK)
            .open(path)
            .map_err(|_| "job_svid_unavailable")?;
        if !file
            .metadata()
            .map_err(|_| "job_svid_unavailable")?
            .is_file()
        {
            return Err("job_svid_invalid");
        }
        let mut bytes = Vec::new();
        file.take((MAX_TOKEN + 3) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "job_svid_unavailable")?;
        // Allow the usual LF/CRLF file ending without accepting arbitrary
        // whitespace padding or embedded header delimiters.
        if bytes.ends_with(b"\n") {
            bytes.pop();
        }
        if bytes.ends_with(b"\r") {
            bytes.pop();
        }
        let value = std::str::from_utf8(&bytes).map_err(|_| "job_svid_invalid")?;
        if !valid_token(value) {
            return Err("job_svid_invalid");
        }
        Ok(value.to_owned())
    }

    /// Wait for the sidecar, bounded by both the Job and startup deadlines.
    /// Cancellation is observed at least every 200ms between filesystem reads.
    pub fn wait_for_bearer(
        &self,
        until: Instant,
        terminated: &AtomicBool,
    ) -> Result<String, &'static str> {
        loop {
            if terminated.load(Ordering::Acquire) {
                return Err("job_terminated");
            }
            if Instant::now() >= until {
                return Err("job_deadline_exceeded");
            }
            match self.bearer() {
                Ok(value) => {
                    if terminated.load(Ordering::Acquire) {
                        return Err("job_terminated");
                    }
                    if Instant::now() >= until {
                        return Err("job_deadline_exceeded");
                    }
                    return Ok(value);
                }
                Err(_) => std::thread::sleep(
                    Duration::from_millis(200).min(until.saturating_duration_since(Instant::now())),
                ),
            }
        }
    }
}

fn identifier(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}
fn valid_token(value: &str) -> bool {
    let base = value.trim_end_matches('=');
    value.len() <= MAX_TOKEN
        && !base.is_empty()
        && base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}
fn valid_server(value: &str) -> bool {
    if value.len() > 4096 {
        return false;
    }
    let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    else {
        return false;
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b))
        || path.split('/').any(|segment| matches!(segment, "." | ".."))
    {
        return false;
    }
    let (valid_host, port) = if let Some(ipv6) = authority.strip_prefix('[') {
        let Some((host, tail)) = ipv6.split_once(']') else {
            return false;
        };
        (
            host.parse::<Ipv6Addr>().is_ok(),
            if tail.is_empty() {
                None
            } else {
                let Some(port) = tail.strip_prefix(':') else {
                    return false;
                };
                Some(port)
            },
        )
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        let valid = !host.is_empty()
            && host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            });
        (valid, port)
    };
    valid_host
        && port.is_none_or(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && matches!(p.parse::<u16>(), Ok(1..))
        })
}
