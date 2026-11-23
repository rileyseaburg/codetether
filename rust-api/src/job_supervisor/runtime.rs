//! One-task native supervisor. Transport currently requires literal loopback
//! HTTP; unsupported endpoints fail before a worker is started.
use super::{
    audit,
    config::Config,
    decide, files,
    polling::{LocalStatusSource, PollError, Poller},
    process::OwnedWorker,
    signals::{Signal, SignalMonitor},
};
use crate::{
    job_process::Invocation,
    json::{Object, Value},
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    time::{Duration, Instant},
};

pub struct Report {
    pub metadata: Value,
    pub exit_code: u8,
}

fn initial() -> Object {
    Object::from([
        ("schema_version".into(), Value::from(1_u64)),
        (
            "diagnostic".into(),
            Value::String("supervisor_error".into()),
        ),
        ("task_status".into(), Value::Null),
        ("workspace_clean".into(), Value::Null),
        ("stash_empty".into(), Value::Null),
        ("unpushed".into(), Value::Null),
        ("local_branch_heads".into(), Value::Null),
        ("cleanup_eligible".into(), Value::Bool(false)),
        (
            "audit_diagnostic".into(),
            Value::String("audit_not_applicable".into()),
        ),
        ("poll_errors".into(), Value::from(0_u64)),
        ("last_poll_error".into(), Value::Null),
        ("worker_exit_code".into(), Value::Null),
    ])
}
fn diagnostic(fields: &mut Object, code: &str) {
    fields.insert("diagnostic".into(), Value::String(code.into()));
}
fn completed(fields: &Object) -> bool {
    fields.get("diagnostic") == Some(&Value::String("task_completed".into()))
}
pub fn failure(code: &str) -> Report {
    let mut fields = initial();
    diagnostic(&mut fields, code);
    Report {
        metadata: Value::Object(fields),
        exit_code: 1,
    }
}

struct Options {
    executable: PathBuf,
    directory: PathBuf,
    root: PathBuf,
    log: Option<PathBuf>,
    minimum: u64,
}
impl Options {
    fn read(env: &BTreeMap<String, String>) -> Result<Self, &'static str> {
        let path = |key, default| {
            let value = PathBuf::from(env.get(key).map_or(default, String::as_str));
            if value.is_absolute() {
                Ok(value)
            } else {
                Err("job_configuration_invalid")
            }
        };
        Ok(Self {
            executable: path("JOB_WORKER_EXECUTABLE", "/usr/local/bin/codetether")?,
            directory: path("JOB_WORKING_DIRECTORY", "/work")?,
            root: path("JOB_WORKSPACE_ROOT", "/var/lib/codetether/repos")?,
            log: env
                .get("JOB_PRIVATE_LOG_PATH")
                .filter(|s| !s.is_empty())
                .map(|_| path("JOB_PRIVATE_LOG_PATH", ""))
                .transpose()?,
            minimum: env
                .get("JOB_MIN_FREE_BYTES")
                .map_or("0", String::as_str)
                .parse()
                .map_err(|_| "job_configuration_invalid")?,
        })
    }
    fn storage(&self, deadline: Instant) -> Result<(), &'static str> {
        if self.minimum == 0 {
            return Ok(());
        }
        std::fs::create_dir_all(&self.root).map_err(|_| "job_storage_unavailable")?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining < Duration::from_millis(1) {
            return Err("job_deadline_exceeded");
        }
        let output = Invocation {
            executable: "/usr/bin/df".into(),
            arguments: vec![
                "--output=avail".into(),
                "-B1".into(),
                self.root.as_os_str().into(),
            ],
            directory: self.directory.clone(),
            environment: vec![("LC_ALL".into(), "C".into())],
            timeout: remaining.min(Duration::from_secs(5)),
            output_limit: 4096,
        }
        .run()
        .map_err(|_| "job_storage_unavailable")?;
        if !output.status.success() {
            return Err("job_storage_unavailable");
        }
        let available = std::str::from_utf8(&output.stdout)
            .ok()
            .and_then(|s| s.lines().last())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or("job_storage_unavailable")?;
        if available < self.minimum {
            Err("job_storage_insufficient")
        } else {
            Ok(())
        }
    }
}

pub fn run(mut environment: BTreeMap<String, String>) -> Report {
    let config = match Config::from_env(&environment) {
        Ok(c) => c,
        Err(e) => return failure(e),
    };
    let mut fields = initial();
    let monitor = SignalMonitor::start();
    let mut worker = None;
    let mut poller = None;
    let deadline = Instant::now() + config.deadline;
    let result = (|| -> Result<(), &'static str> {
        let monitor = monitor.as_ref().map_err(|e| *e)?;
        let options = Options::read(&environment)?;
        let source = LocalStatusSource::new(config.clone())?;
        let token = config.wait_for_bearer(
            deadline.min(Instant::now() + Duration::from_secs(60)),
            monitor.cancelled(),
        )?;
        options.storage(deadline)?;
        if monitor
            .cancelled()
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err("job_terminated");
        }
        environment.insert("CODETETHER_TOKEN".into(), token);
        environment.insert("CODETETHER_SERVER".into(), config.server.clone());
        environment.insert("CODETETHER_WORKER_TARGETED_ONLY".into(), "1".into());
        environment.insert(
            "HOME".into(),
            options.directory.to_string_lossy().into_owned(),
        );
        environment.insert(
            "XDG_CONFIG_HOME".into(),
            options
                .directory
                .join(".config")
                .to_string_lossy()
                .into_owned(),
        );
        environment.insert(
            "XDG_DATA_HOME".into(),
            options
                .directory
                .join(".local/share")
                .to_string_lossy()
                .into_owned(),
        );
        let env: Vec<(OsString, OsString)> = environment
            .iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        let args = vec![
            "worker".into(),
            "--server".into(),
            config.server.clone().into(),
            "--name".into(),
            config.worker_name.clone().into(),
            "--workspaces".into(),
            options.root.as_os_str().into(),
            "--auto-approve".into(),
            if config.read_only { "safe" } else { "all" }.into(),
            "--max-concurrent-tasks".into(),
            "1".into(),
        ];
        worker = Some(OwnedWorker::spawn_with_log(
            &options.executable,
            &args,
            &options.directory,
            &env,
            options.log.as_deref(),
        )?);
        poller = Some(Poller::start(source, deadline)?);
        let mut errors = 0_u64;
        loop {
            if monitor.signal()?.is_some() {
                return Err("job_terminated");
            }
            if Instant::now() >= deadline {
                return Err("job_deadline_exceeded");
            }
            let observation = poller.as_ref().ok_or("supervisor_error")?.next(
                Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())),
            );
            let status = match observation {
                Some(Ok(status)) => {
                    fields.insert("task_status".into(), Value::String(status.as_str().into()));
                    Some(status)
                }
                Some(Err(error)) => {
                    errors = errors.saturating_add(1);
                    fields.insert("poll_errors".into(), Value::from(errors));
                    fields.insert(
                        "last_poll_error".into(),
                        Value::String(error.diagnostic().into()),
                    );
                    if let PollError::Http(status) = error {
                        fields.insert("last_http_status".into(), Value::from(u64::from(status)));
                    }
                    None
                }
                None => None,
            };
            // Terminal observations take precedence over a coincident worker
            // exit; termination and deadline always take precedence over both.
            let outcome = decide(
                status,
                monitor.signal()?.is_some(),
                Instant::now() >= deadline,
                false,
            );
            if let Some(outcome) = outcome {
                diagnostic(&mut fields, outcome.diagnostic());
                return Ok(());
            }
            if worker.as_ref().ok_or("supervisor_error")?.exited()? {
                return Err("worker_exited_before_terminal_task");
            }
        }
    })();
    if let Err(error) = result {
        diagnostic(&mut fields, error);
    }
    drop(poller);
    if let Some(mut worker) = worker {
        let signal = monitor
            .as_ref()
            .ok()
            .and_then(|m| m.signal().ok().flatten())
            .unwrap_or(Signal::Terminate);
        match worker.shutdown_with(signal) {
            Ok(status) => {
                if let Some(code) = status.code().or_else(|| status.signal().map(|n| -n)) {
                    fields.insert("worker_exit_code".into(), Value::from(i64::from(code)));
                }
            }
            Err(_) => diagnostic(&mut fields, "worker_shutdown_unconfirmed"),
        }
    }
    if let Ok(monitor) = &monitor
        && completed(&fields)
        && !config.read_only
    {
        let result = config
            .workspace
            .as_deref()
            .ok_or("audit_workspace_unspecified")
            .and_then(|path| audit::audit(path, deadline, monitor.cancelled()));
        let code = match result {
            Ok(evidence) => {
                fields.insert(
                    "cleanup_eligible".into(),
                    Value::Bool(evidence.cleanup_eligible()),
                );
                fields.insert(
                    "workspace_clean".into(),
                    Value::Bool(evidence.workspace_clean),
                );
                fields.insert("stash_empty".into(), Value::Bool(evidence.stash_empty));
                fields.insert("unpushed".into(), Value::Bool(evidence.unpushed));
                fields.insert("head_sha".into(), Value::String(evidence.head_sha));
                fields.insert(
                    "local_branch_heads".into(),
                    Value::Object(
                        evidence
                            .local_branch_heads
                            .into_iter()
                            .map(|(k, v)| (k, Value::String(v)))
                            .collect(),
                    ),
                );
                "audit_local_refs_only"
            }
            Err(error) => error,
        };
        fields.insert("audit_diagnostic".into(), Value::String(code.into()));
    }
    let signal = match monitor
        .as_ref()
        .map_err(|e| *e)
        .and_then(SignalMonitor::signal)
    {
        Ok(Some(signal)) => {
            diagnostic(&mut fields, "job_terminated");
            fields.insert("signal".into(), Value::from(u64::from(signal.number())));
            fields.insert("cleanup_eligible".into(), Value::Bool(false));
            Some(signal)
        }
        Ok(None) => None,
        Err(error) => {
            diagnostic(&mut fields, error);
            fields.insert("cleanup_eligible".into(), Value::Bool(false));
            None
        }
    };
    if files::write_result(&config.result_path, &Value::Object(fields.clone())).is_err() {
        diagnostic(&mut fields, "job_result_write_failed");
        fields.insert("cleanup_eligible".into(), Value::Bool(false));
    }
    let exit_code =
        signal.map_or_else(|| if completed(&fields) { 0 } else { 1 }, Signal::exit_code);
    Report {
        metadata: Value::Object(fields),
        exit_code,
    }
}
