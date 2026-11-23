#![cfg(target_os = "linux")]
use codetether_api::{
    job_supervisor::{
        files::{open_log, write_result},
        process::OwnedWorker,
    },
    json::{self, Value},
};
use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "ct-private-files-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn no_temporary_files(&self) {
        assert!(fs::read_dir(&self.0).unwrap().all(|p| {
            !p.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".codetether-job-")
        }));
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn results_replace_links_without_modifying_their_targets() {
    let f = Fixture::new();
    let result = f.0.join("result");
    let original = f.0.join("original");
    fs::write(&original, "keep this").unwrap();
    symlink(&original, &result).unwrap();
    write_result(&result, &Value::String("done".into())).unwrap();
    assert!(!result.is_symlink());
    assert_eq!(fs::read_to_string(&original).unwrap(), "keep this");
    assert_eq!(fs::read_to_string(&result).unwrap(), "\"done\"\n");
    assert_eq!(
        fs::metadata(&result).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::remove_file(&result).unwrap();
    fs::hard_link(&original, &result).unwrap();
    write_result(&result, &Value::Bool(true)).unwrap();
    assert_eq!(
        json::parse(&fs::read_to_string(&result).unwrap()).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(fs::read_to_string(&original).unwrap(), "keep this");
    f.no_temporary_files();
}

#[test]
fn failed_result_publication_cleans_temporary_files() {
    let f = Fixture::new();
    let directory = f.0.join("directory");
    fs::create_dir(&directory).unwrap();
    assert!(write_result(&directory, &Value::Null).is_err());
    assert!(directory.is_dir());
    assert!(write_result(Path::new("relative"), &Value::Null).is_err());
    assert!(write_result(&f.0.join("missing/parent"), &Value::Null).is_err());
    f.no_temporary_files();
}

#[test]
fn logs_are_private_and_refuse_symlinks_and_special_files() {
    let f = Fixture::new();
    let original = f.0.join("original");
    let log = f.0.join("log");
    fs::write(&original, "retain original").unwrap();
    symlink(&original, &log).unwrap();
    assert!(open_log(&log).is_err());
    assert_eq!(fs::read_to_string(&original).unwrap(), "retain original");
    fs::remove_file(&log).unwrap();
    fs::hard_link(&original, &log).unwrap();
    let mut file = open_log(&log).unwrap();
    file.write_all(b"private output").unwrap();
    drop(file);
    assert_eq!(fs::read_to_string(&log).unwrap(), "private output");
    assert_eq!(fs::read_to_string(&original).unwrap(), "retain original");
    assert_eq!(
        fs::metadata(&log).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::remove_file(&log).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&log)
            .status()
            .unwrap()
            .success()
    );
    assert!(open_log(&log).is_err());
    assert!(open_log(&f.0).is_err());
    f.no_temporary_files();
}

#[test]
fn worker_stdout_and_stderr_go_to_private_log() {
    let f = Fixture::new();
    let log = f.0.join("worker.log");
    let worker = OwnedWorker::spawn_with_log(
        Path::new("/bin/sh"),
        &[
            "-c".into(),
            "printf stdout-secret; printf stderr-secret >&2; exit 0".into(),
        ],
        &f.0,
        &[],
        Some(&log),
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    while !worker.exited().unwrap() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(worker);
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "stdout-secretstderr-secret"
    );
    assert_eq!(
        fs::metadata(log).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
