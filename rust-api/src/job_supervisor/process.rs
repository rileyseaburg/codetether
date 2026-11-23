//! Owned worker sessions using Linux procfs, setsid, and Bash's kill builtin.
//! The leader is never reaped until its process group has received SIGKILL,
//! keeping its PID reserved throughout group shutdown.
use crate::job_process::Invocation;
use std::{
    ffi::OsString,
    fs,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Identity {
    parent: u32,
    group: u32,
    session: u32,
    started: u64,
    zombie: bool,
}

pub struct OwnedWorker {
    child: Option<Child>,
    started: u64,
}

impl OwnedWorker {
    /// Starts a new session with private/null output and an explicit environment.
    /// The supervisor must exclusively own child reaping and use default SIGCHLD.
    pub fn spawn(
        executable: &Path,
        arguments: &[OsString],
        directory: &Path,
        environment: &[(OsString, OsString)],
    ) -> Result<Self, &'static str> {
        Self::spawn_with_log(executable, arguments, directory, environment, None)
    }

    pub fn spawn_with_log(
        executable: &Path,
        arguments: &[OsString],
        directory: &Path,
        environment: &[(OsString, OsString)],
        log_path: Option<&Path>,
    ) -> Result<Self, &'static str> {
        if !executable.is_absolute() || !directory.is_absolute() {
            return Err("worker_start_failed");
        }
        check_reaping_policy()?;
        let (stdout, stderr) = if let Some(path) = log_path {
            let file = super::files::open_log(path).map_err(|_| "worker_log_unavailable")?;
            let error_file = file.try_clone().map_err(|_| "worker_log_unavailable")?;
            (Stdio::from(file), Stdio::from(error_file))
        } else {
            (Stdio::null(), Stdio::null())
        };
        // This child inherits our existing process group, so it is not a group
        // leader. setsid therefore execs without forking. Verify the resulting
        // PID/session/parent before accepting ownership.
        let mut child = Command::new("/usr/bin/env")
            .arg("--default-signal=INT,TERM,CHLD")
            .arg("/usr/bin/setsid")
            .arg("--")
            .arg(executable)
            .args(arguments)
            .current_dir(directory)
            .env_clear()
            .envs(environment.iter().cloned())
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .map_err(|_| "worker_start_failed")?;
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(identity) = identity(child.id()) {
                if identity.parent == std::process::id()
                    && identity.group == child.id()
                    && identity.session == child.id()
                {
                    return Ok(Self {
                        child: Some(child),
                        started: identity.started,
                    });
                }
                if identity.zombie {
                    let _ = child.wait();
                    return Err("worker_start_failed");
                }
            }
            if Instant::now() >= until {
                let _ = child.kill();
                // No group was established; do not signal an unowned group.
                // Child::wait is avoided here because an uninterruptible child
                // must not make startup hang indefinitely.
                let _ = child.try_wait();
                return Err("worker_start_failed");
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Non-reaping exit observation; unlike Child::try_wait this retains the PID.
    pub fn exited(&self) -> Result<bool, &'static str> {
        self.owned_identity().map(|i| i.zombie)
    }

    fn owned_identity(&self) -> Result<Identity, &'static str> {
        let pid = self.id().ok_or("worker_ownership_lost")?;
        let value = identity(pid)?;
        if value.parent != std::process::id()
            || value.group != pid
            || value.session != pid
            || value.started != self.started
        {
            return Err("worker_ownership_lost");
        }
        Ok(value)
    }

    fn signal_group(&self, signal: &str) -> Result<(), &'static str> {
        self.owned_identity()?;
        let pid = self.id().ok_or("worker_ownership_lost")?;
        let result = Invocation {
            // procps kill can mistake small negative group IDs for signal
            // options even after `--`. Bash's builtin handles container PIDs.
            // The command is constant; values are separate positional args.
            executable: "/bin/bash".into(),
            arguments: [
                "--noprofile".into(),
                "--norc".into(),
                "-c".into(),
                "kill -s \"$1\" -- \"-$2\"".into(),
                "codetether-worker-signal".into(),
                signal.into(),
                pid.to_string().into(),
            ]
            .into(),
            directory: "/".into(),
            environment: vec![],
            timeout: Duration::from_secs(1),
            output_limit: 4096,
        }
        .run()
        .map_err(|_| "worker_shutdown_unconfirmed")?;
        if !result.status.success() {
            return Err("worker_shutdown_unconfirmed");
        }
        Ok(())
    }

    /// Give every descendant the full five-second grace period, even if the
    /// session leader exits earlier, then kill the group before reaping it.
    pub fn shutdown(&mut self) -> Result<ExitStatus, &'static str> {
        self.shutdown_with(super::signals::Signal::Terminate)
    }

    pub fn shutdown_with(
        &mut self,
        signal: super::signals::Signal,
    ) -> Result<ExitStatus, &'static str> {
        let _ = self.signal_group(signal.name());
        thread::sleep(Duration::from_secs(5));
        self.signal_group("KILL")?;
        self.reap(Instant::now() + Duration::from_secs(2))
    }

    fn reap(&mut self, until: Instant) -> Result<ExitStatus, &'static str> {
        loop {
            if self.exited()? {
                let status = self
                    .child
                    .as_mut()
                    .ok_or("worker_ownership_lost")?
                    .wait()
                    .map_err(|_| "worker_shutdown_unconfirmed")?;
                self.child = None;
                return Ok(status);
            }
            if Instant::now() >= until {
                return Err("worker_shutdown_unconfirmed");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for OwnedWorker {
    fn drop(&mut self) {
        if self.child.is_some() && self.signal_group("KILL").is_ok() {
            let _ = self.reap(Instant::now() + Duration::from_secs(2));
        }
    }
}

fn check_reaping_policy() -> Result<(), &'static str> {
    if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        return Err("worker_platform_unsupported");
    }
    let status = fs::read_to_string("/proc/self/status").map_err(|_| "worker_start_failed")?;
    for key in ["SigIgn:\t", "SigCgt:\t"] {
        let mask = status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
            .ok_or("worker_start_failed")?;
        // Linux x86_64/aarch64 SIGCHLD is 17. These are the supported Job hosts.
        if mask & (1 << 16) != 0 {
            return Err("worker_reaping_policy_invalid");
        }
    }
    Ok(())
}

fn identity(pid: u32) -> Result<Identity, &'static str> {
    let bytes = fs::read(format!("/proc/{pid}/stat")).map_err(|_| "worker_ownership_lost")?;
    // comm may contain spaces and parentheses; the last ')' closes it.
    let end = bytes
        .iter()
        .rposition(|b| *b == b')')
        .ok_or("worker_ownership_lost")?;
    let fields: Vec<_> = std::str::from_utf8(&bytes[end + 1..])
        .map_err(|_| "worker_ownership_lost")?
        .split_ascii_whitespace()
        .collect();
    let number = |index| {
        fields
            .get(index)
            .and_then(|s: &&str| s.parse::<u32>().ok())
            .ok_or("worker_ownership_lost")
    };
    Ok(Identity {
        parent: number(1)?,
        group: number(2)?,
        session: number(3)?,
        started: fields
            .get(19)
            .and_then(|s| s.parse().ok())
            .ok_or("worker_ownership_lost")?,
        zombie: matches!(fields.first(), Some(&"Z") | Some(&"X")),
    })
}
