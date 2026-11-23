//! Bounded output for one-shot job tools, using the host's GNU timeout utility.
//! This is for Git/bootstrap commands inside an isolated Job, not a sandbox for
//! hostile programs or an in-process replacement for a workload supervisor.
use std::os::unix::process::ExitStatusExt;
use std::{
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub struct Invocation {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub directory: PathBuf,
    pub environment: Vec<(OsString, OsString)>,
    pub timeout: Duration,
    pub output_limit: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unavailable,
    Timeout,
    OutputLimit,
    OutputRead,
}
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
impl Invocation {
    pub fn run(&self) -> Result<Output, Error> {
        if !self.executable.is_absolute()
            || !self.directory.is_absolute()
            || self.timeout < Duration::from_millis(1)
            || self.timeout > Duration::from_secs(3600)
            || !(1..=4 * 1024 * 1024).contains(&self.output_limit)
        {
            return Err(Error::Invalid);
        }
        let mut child = Command::new(Path::new("/usr/bin/timeout"))
            .args(["--signal=TERM", "--kill-after=1s", "--"])
            .arg(format!("{:.6}s", self.timeout.as_secs_f64()))
            .arg(&self.executable)
            .args(&self.arguments)
            .current_dir(&self.directory)
            .env_clear()
            .envs(self.environment.iter().cloned())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| Error::Unavailable)?;
        // GNU timeout owns the command's process group and escalates TERM to
        // KILL. No shell interpolation or ambient credential logging occurs.
        let until = Instant::now() + self.timeout + Duration::from_secs(2);
        let stdout = capture(
            child.stdout.take().ok_or(Error::Unavailable)?,
            self.output_limit,
        );
        let stderr = capture(
            child.stderr.take().ok_or(Error::Unavailable)?,
            self.output_limit,
        );
        let status = child.wait().map_err(|_| Error::Unavailable)?;
        if matches!(status.code(), Some(124 | 137)) || status.signal() == Some(9) {
            return Err(Error::Timeout);
        }
        if matches!(status.code(), Some(125..=127)) {
            return Err(Error::Unavailable);
        }
        let stdout = receive(stdout, until)?;
        let stderr = receive(stderr, until)?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
}
fn capture(
    mut reader: impl Read + Send + 'static,
    limit: usize,
) -> mpsc::Receiver<Result<Vec<u8>, Error>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = match reader
            .by_ref()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
        {
            Err(_) => Err(Error::OutputRead),
            Ok(_) if bytes.len() > limit => Err(Error::OutputLimit),
            Ok(_) => Ok(bytes),
        };
        // Closing an over-budget pipe prevents unbounded buffering. A command
        // ignoring the broken pipe is still subject to GNU timeout's deadline.
        drop(reader);
        let _ = sender.send(result);
    });
    receiver
}
fn receive(
    receiver: mpsc::Receiver<Result<Vec<u8>, Error>>,
    until: Instant,
) -> Result<Vec<u8>, Error> {
    match receiver.recv_timeout(until.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::Timeout),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::OutputRead),
    }
}
