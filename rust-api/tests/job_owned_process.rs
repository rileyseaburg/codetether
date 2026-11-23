#![cfg(target_os = "linux")]
use codetether_api::job_supervisor::process::OwnedWorker;
use std::{
    ffi::OsString,
    fs,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "ct-owned-process-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn spawn(&self, script: &str) -> OwnedWorker {
        OwnedWorker::spawn(
            Path::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from(script)],
            &self.0,
            &[(OsString::from("PATH"), OsString::from("/usr/bin:/bin"))],
        )
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !predicate() {
        assert!(Instant::now() < deadline, "condition timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn state(pid: u32) -> Option<char> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    text[text.rfind(')')? + 1..]
        .split_ascii_whitespace()
        .next()?
        .chars()
        .next()
}

#[test]
fn observes_exit_without_reaping_until_group_shutdown() {
    let f = Fixture::new();
    let mut worker = f.spawn("exit 42");
    let pid = worker.id().unwrap();
    until(|| worker.exited().unwrap());
    assert_eq!(state(pid), Some('Z'));
    assert!(worker.exited().unwrap());
    assert_eq!(state(pid), Some('Z'));
    let status = worker.shutdown().unwrap();
    assert_eq!(status.code(), Some(42));
    assert_eq!(worker.id(), None);
    assert_eq!(state(pid), None);
}

#[test]
fn kills_term_ignoring_group_and_reaps_owned_leader() {
    let f = Fixture::new();
    let mut worker = f.spawn("trap '' TERM; /bin/sh -c 'trap \"\" TERM; while :; do sleep 1; done' & echo $! > descendant; echo ready > ready; while :; do sleep 1; done");
    until(|| f.0.join("ready").exists());
    let descendant: u32 = fs::read_to_string(f.0.join("descendant"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!worker.exited().unwrap());
    let start = Instant::now();
    let status = worker.shutdown().unwrap();
    assert!(start.elapsed() >= Duration::from_secs(5));
    assert_eq!(status.signal(), Some(9));
    until(|| matches!(state(descendant), None | Some('Z') | Some('X')));
}

#[test]
fn drop_stops_worker_without_leaving_a_live_process() {
    let f = Fixture::new();
    let worker = f.spawn("while :; do sleep 1; done");
    let pid = worker.id().unwrap();
    drop(worker);
    assert_eq!(state(pid), None);
}

#[test]
fn rejects_relative_executables_and_directories() {
    assert_eq!(
        OwnedWorker::spawn(Path::new("sh"), &[], Path::new("/"), &[]).err(),
        Some("worker_start_failed")
    );
    assert_eq!(
        OwnedWorker::spawn(Path::new("/bin/sh"), &[], Path::new("relative"), &[]).err(),
        Some("worker_start_failed")
    );
}
