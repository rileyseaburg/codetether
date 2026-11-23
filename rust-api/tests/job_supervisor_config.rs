#![cfg(target_os = "linux")]
use codetether_api::job_supervisor::config::Config;
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::{Duration, Instant},
};

fn env() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("JOB_TASK_ID".into(), "task-1".into()),
        ("JOB_WORKER_NAME".into(), "job-worker-1".into()),
        ("CODETETHER_SERVER".into(), "https://server.example/".into()),
        ("CODETETHER_TOKEN".into(), "secret-token".into()),
    ])
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "ct-job-config-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn config(&self) -> Config {
        let mut values = env();
        values.insert(
            "CODETETHER_SVID_PATH".into(),
            self.0.join("svid").to_str().unwrap().into(),
        );
        Config::from_env(&values).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn accepts_settings_and_rejects_ambiguous_or_injected_inputs() {
    let config = Config::from_env(&env()).unwrap();
    assert_eq!(config.server, "https://server.example");
    assert_eq!(config.deadline, Duration::from_secs(3600));
    assert!(!config.read_only);
    assert_eq!(config.bearer().unwrap(), "secret-token");
    for server in [
        "http://127.0.0.1:8000",
        "https://[::1]:8443/api",
        "https://a2a-server.namespace.svc.cluster.local/api/v1",
    ] {
        let mut values = env();
        values.insert("CODETETHER_SERVER".into(), server.into());
        assert!(Config::from_env(&values).is_ok());
    }
    for (key, value) in [
        ("JOB_DEADLINE_SECONDS", "NaN"),
        ("JOB_DEADLINE_SECONDS", "inf"),
        ("JOB_DEADLINE_SECONDS", "-1"),
        ("JOB_DEADLINE_SECONDS", "0"),
        ("JOB_DEADLINE_SECONDS", "1e100"),
        ("JOB_READ_ONLY", "maybe"),
        ("JOB_TASK_ID", "../task"),
        ("JOB_WORKER_NAME", "worker\n"),
        ("JOB_RESULT_PATH", "relative"),
        ("JOB_RESULT_PATH", "/"),
        ("JOB_WORKSPACE_PATH", "relative"),
        ("CODETETHER_TOKEN", ""),
        ("CODETETHER_TOKEN", "token\r\nX: injected"),
        ("CODETETHER_SERVER", "https://user:password@host"),
        ("CODETETHER_SERVER", "https://host?query"),
        ("CODETETHER_SERVER", "https://host/#fragment"),
        ("CODETETHER_SERVER", "https://host:0"),
        ("CODETETHER_SERVER", "https://host:65536"),
        ("CODETETHER_SERVER", "https://host/%2fsecret"),
        ("CODETETHER_SERVER", "https://host/a/../b"),
        ("CODETETHER_SERVER", "https://[invalid]/api"),
        ("CODETETHER_SVID_PATH", "relative"),
    ] {
        let mut values = env();
        values.insert(key.into(), value.into());
        assert_eq!(
            Config::from_env(&values).err(),
            Some("job_configuration_invalid"),
            "{key}: {value}"
        );
    }
    for key in [
        "JOB_TASK_ID",
        "JOB_WORKER_NAME",
        "CODETETHER_SERVER",
        "CODETETHER_TOKEN",
    ] {
        let mut values = env();
        values.remove(key);
        assert_eq!(
            Config::from_env(&values).err(),
            Some("job_configuration_invalid")
        );
    }
}

#[test]
fn rotating_files_are_reread_without_shared_token_fallback() {
    let fixture = Fixture::new();
    let config = fixture.config();
    let mut no_token = env();
    no_token.remove("CODETETHER_TOKEN");
    no_token.insert(
        "CODETETHER_SVID_PATH".into(),
        fixture.0.join("svid").to_str().unwrap().into(),
    );
    assert!(Config::from_env(&no_token).is_ok());
    assert_eq!(config.bearer(), Err("job_svid_unavailable"));
    let path = fixture.0.join("svid");
    fs::write(&path, "first.jwt.token\r\n").unwrap();
    assert_eq!(config.bearer().unwrap(), "first.jwt.token");
    let next = fixture.0.join("next");
    fs::write(&next, "second.jwt.token").unwrap();
    fs::rename(next, &path).unwrap();
    assert_eq!(config.bearer().unwrap(), "second.jwt.token");
    for bytes in [
        vec![],
        b"bad\ntoken".to_vec(),
        vec![0xff],
        vec![b'a'; 4097],
        b" token ".to_vec(),
    ] {
        fs::write(&path, bytes).unwrap();
        assert_eq!(config.bearer(), Err("job_svid_invalid"));
    }
    fs::remove_file(&path).unwrap();
    assert_eq!(config.bearer(), Err("job_svid_unavailable"));
    let status = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(config.bearer(), Err("job_svid_invalid"));
}

#[test]
fn sidecar_wait_honors_arrival_deadline_and_termination() {
    let fixture = Fixture::new();
    let config = fixture.config();
    let stop = AtomicBool::new(false);
    assert_eq!(
        config.wait_for_bearer(Instant::now(), &stop),
        Err("job_deadline_exceeded")
    );
    stop.store(true, Ordering::Release);
    assert_eq!(
        config.wait_for_bearer(Instant::now() + Duration::from_secs(1), &stop),
        Err("job_terminated")
    );
    stop.store(false, Ordering::Release);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            fs::write(fixture.0.join("svid"), "arrived.jwt.token").unwrap();
        });
        assert_eq!(
            config
                .wait_for_bearer(Instant::now() + Duration::from_secs(2), &stop)
                .unwrap(),
            "arrived.jwt.token"
        );
    });
    fs::remove_file(fixture.0.join("svid")).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            stop.store(true, Ordering::Release);
        });
        assert_eq!(
            config.wait_for_bearer(Instant::now() + Duration::from_secs(2), &stop),
            Err("job_terminated")
        );
    });
}
