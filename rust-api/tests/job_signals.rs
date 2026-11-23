#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use codetether_api::job_supervisor::{
    process::OwnedWorker,
    signals::{Signal, SignalMonitor},
};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

#[test]
fn signal_child_entry() {
    let Some(ready) = std::env::var_os("CT_SIGNAL_TEST_READY") else {
        return;
    };
    let monitor = SignalMonitor::start().unwrap();
    let mut worker = OwnedWorker::spawn(
        Path::new("/bin/sleep"),
        &[OsString::from("60")],
        Path::new("/"),
        &[],
    )
    .unwrap();
    let pid = worker.id().unwrap();
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let blocked = status
        .lines()
        .find_map(|line| line.strip_prefix("SigBlk:"))
        .unwrap();
    assert_eq!(
        u64::from_str_radix(blocked.trim(), 16).unwrap() & 0x4002,
        0,
        "worker inherited blocked INT/TERM"
    );
    fs::write(ready, pid.to_string()).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !monitor.cancelled().load(Ordering::Acquire) {
        assert!(Instant::now() < until, "signal monitor did not cancel");
        std::thread::sleep(Duration::from_millis(10));
    }
    let signal = monitor.signal().unwrap().unwrap();
    worker.shutdown_with(signal).unwrap();
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    std::process::exit(i32::from(signal.exit_code()));
}

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check(signal: Signal) {
    let root = std::env::temp_dir().join(format!(
        "ct-signal-{}-{}",
        std::process::id(),
        signal.number()
    ));
    fs::create_dir(&root).unwrap();
    let f = Fixture(root);
    let ready = f.0.join("ready");
    let mut child = Command::new("/usr/bin/env")
        .args(["--default-signal=INT,TERM,CHLD", "--block-signal=INT,TERM"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "signal_child_entry", "--nocapture"])
        .env("CT_SIGNAL_TEST_READY", &ready)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready.exists() {
        if Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("signal helper failed to start");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Only signal the child we own, after it has verified worker signal masks.
    let status = Command::new("/usr/bin/kill")
        .args([
            "--signal",
            &signal.number().to_string(),
            "--",
            &child.id().to_string(),
        ])
        .status()
        .unwrap();
    assert!(status.success());
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(i32::from(signal.exit_code())));
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("signal helper did not stop");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn term_cancels_and_shuts_down_worker() {
    check(Signal::Terminate);
}
#[test]
fn interrupt_cancels_and_shuts_down_worker() {
    check(Signal::Interrupt);
}
#[test]
fn refuses_to_start_without_blocked_termination_signals() {
    assert_eq!(
        SignalMonitor::start().err(),
        Some("job_signal_mask_invalid")
    );
}
