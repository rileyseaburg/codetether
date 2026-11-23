#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use codetether_api::json::{self, Object, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "ct-supervisor-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("work")).unwrap();
        let f = Self(root);
        f.worker(false);
        f
    }
    fn worker(&self, exit_early: bool) {
        let path = self.0.join("worker");
        fs::write(&path, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > args\nprintf '%s\\n' \"$$\" > worker.pid\nprintf worker-private-stdout\nprintf worker-private-stderr >&2\n{}\n", if exit_early { "exit 0" } else { "trap 'exit 0' TERM INT\nfor i in $(seq 1 20); do sleep 1; done" })).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn environment(&self, server: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("JOB_TASK_ID".into(), "task-1".into()),
            ("JOB_WORKER_NAME".into(), "test-worker".into()),
            ("CODETETHER_SERVER".into(), server.into()),
            ("CODETETHER_TOKEN".into(), "private-bearer".into()),
            ("JOB_DEADLINE_SECONDS".into(), "15".into()),
            ("JOB_READ_ONLY".into(), "true".into()),
            (
                "JOB_WORKER_EXECUTABLE".into(),
                self.0.join("worker").to_str().unwrap().into(),
            ),
            (
                "JOB_WORKING_DIRECTORY".into(),
                self.0.join("work").to_str().unwrap().into(),
            ),
            (
                "JOB_WORKSPACE_ROOT".into(),
                self.0.join("repos").to_str().unwrap().into(),
            ),
            (
                "JOB_RESULT_PATH".into(),
                self.0.join("result.json").to_str().unwrap().into(),
            ),
            (
                "JOB_PRIVATE_LOG_PATH".into(),
                self.0.join("worker.log").to_str().unwrap().into(),
            ),
        ])
    }
    fn spawn(&self, env: &BTreeMap<String, String>) -> Child {
        Command::new(env!("CARGO_BIN_EXE_codetether-job-supervisor"))
            .env_clear()
            .envs(env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }
    fn run(&self, env: &BTreeMap<String, String>) -> (Output, Object) {
        finish(self.spawn(env))
    }
    fn result(&self, fields: &Object) {
        assert_eq!(
            json::parse(&fs::read_to_string(self.0.join("result.json")).unwrap()).unwrap(),
            Value::Object(fields.clone())
        );
        assert_eq!(
            fs::metadata(self.0.join("result.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn finish(mut child: Child) -> (Output, Object) {
    let until = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("supervisor hung");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert!(!text.contains("private-bearer"));
    assert!(!text.contains("worker-private"));
    let Value::Object(fields) = json::parse(&text).unwrap() else {
        panic!("expected metadata")
    };
    (output, fields)
}
fn diagnostic(fields: &Object) -> &str {
    let Value::String(code) = &fields["diagnostic"] else {
        panic!("missing diagnostic")
    };
    code
}

struct Api {
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Api {
    fn new(id: &str, status: &str, ready: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let body = format!(r#"{{"id":"{id}","status":"{status}"}}"#);
        let pending = format!(r#"{{"id":"{id}","status":"running"}}"#);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    headers.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                assert!(headers.starts_with("GET /v1/agent/tasks/task-1 HTTP/1.1"));
                assert!(headers.contains("Authorization: Bearer private-bearer\r\n"));
                let body = if ready.exists() { &body } else { &pending };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            url,
            stop,
            thread: Some(thread),
        }
    }
}
impl Drop for Api {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}
fn git(path: &Path, args: &[&str]) {
    let output = Command::new("/usr/bin/git")
        .args(args)
        .current_dir(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn completed_task_stops_worker_audits_workspace_and_writes_private_metadata() {
    let f = Fixture::new();
    let api = Api::new("task-1", "completed", f.0.join("work/worker.pid"));
    let workspace = f.0.join("checkout");
    fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-b", "main"]);
    fs::write(workspace.join("file"), "committed\n").unwrap();
    git(&workspace, &["add", "."]);
    git(&workspace, &["commit", "-m", "initial"]);
    git(
        &workspace,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    let mut env = f.environment(&api.url);
    env.insert("JOB_READ_ONLY".into(), "false".into());
    env.insert(
        "JOB_WORKSPACE_PATH".into(),
        workspace.to_str().unwrap().into(),
    );
    let (output, fields) = f.run(&env);
    assert!(output.status.success());
    assert_eq!(diagnostic(&fields), "task_completed");
    assert_eq!(fields["cleanup_eligible"], Value::Bool(true));
    f.result(&fields);
    let pid = fs::read_to_string(f.0.join("work/worker.pid")).unwrap();
    assert!(!Path::new(&format!("/proc/{}", pid.trim())).exists());
    let log = fs::read_to_string(f.0.join("worker.log")).unwrap();
    assert!(log.contains("worker-private-stdout"));
    assert!(log.contains("worker-private-stderr"));
    let args = fs::read_to_string(f.0.join("work/args")).unwrap();
    assert!(args.contains("--auto-approve\nall\n--max-concurrent-tasks\n1\n"));
}

#[test]
fn worker_exit_and_wrong_task_responses_cannot_report_success() {
    let f = Fixture::new();
    f.worker(true);
    let api = Api::new("task-1", "running", f.0.join("work/worker.pid"));
    let (output, fields) = f.run(&f.environment(&api.url));
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(diagnostic(&fields), "worker_exited_before_terminal_task");
    f.result(&fields);
    f.worker(false);
    let wrong = Api::new("other-task", "completed", f.0.join("work/worker.pid"));
    let mut env = f.environment(&wrong.url);
    env.insert("JOB_DEADLINE_SECONDS".into(), "0.5".into());
    let (output, fields) = f.run(&env);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(diagnostic(&fields), "job_deadline_exceeded");
    assert_eq!(
        fields["last_poll_error"],
        Value::String("task_poll_identity_invalid".into())
    );
    assert_eq!(fields["cleanup_eligible"], Value::Bool(false));
}

#[test]
fn task_failure_and_cancellation_are_terminal_failures() {
    for status in ["failed", "cancelled"] {
        let f = Fixture::new();
        let api = Api::new("task-1", status, f.0.join("work/worker.pid"));
        let (output, fields) = f.run(&f.environment(&api.url));
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(diagnostic(&fields), format!("task_{status}"));
        assert_eq!(fields["cleanup_eligible"], Value::Bool(false));
        f.result(&fields);
    }
}

#[test]
fn interrupt_produces_metadata_and_exit_130() {
    let f = Fixture::new();
    let api = Api::new("task-1", "running", f.0.join("work/worker.pid"));
    let mut child = f.spawn(&f.environment(&api.url));
    let until = Instant::now() + Duration::from_secs(5);
    while !f.0.join("work/worker.pid").exists() {
        assert!(Instant::now() < until);
        assert!(child.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        Command::new("/usr/bin/kill")
            .args(["--signal", "INT", "--", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let (output, fields) = finish(child);
    assert_eq!(output.status.code(), Some(130));
    assert_eq!(diagnostic(&fields), "job_terminated");
    assert_eq!(fields["cleanup_eligible"], Value::Bool(false));
    f.result(&fields);
}

#[test]
fn rejects_unsupported_transport_and_insufficient_storage_before_worker_start() {
    let f = Fixture::new();
    let (output, fields) = f.run(&f.environment("https://example.invalid"));
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(diagnostic(&fields), "job_transport_unavailable");
    assert!(!f.0.join("work/worker.pid").exists());
    let mut env = f.environment("http://127.0.0.1:1");
    env.insert("JOB_MIN_FREE_BYTES".into(), u64::MAX.to_string());
    let (output, fields) = f.run(&env);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(diagnostic(&fields), "job_storage_insufficient");
    assert!(!f.0.join("work/worker.pid").exists());
}

#[test]
fn result_write_failure_overrides_completed_task() {
    let f = Fixture::new();
    let api = Api::new("task-1", "completed", f.0.join("work/worker.pid"));
    let mut env = f.environment(&api.url);
    env.insert(
        "JOB_RESULT_PATH".into(),
        f.0.join("work").to_str().unwrap().into(),
    );
    let (output, fields) = f.run(&env);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(diagnostic(&fields), "job_result_write_failed");
    assert_eq!(fields["cleanup_eligible"], Value::Bool(false));
}
