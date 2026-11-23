#![cfg(target_os = "linux")]
use codetether_api::job_process::{Error, Invocation};
use std::{
    ffi::OsString,
    path::PathBuf,
    time::{Duration, Instant},
};
fn invocation(script: &str) -> Invocation {
    Invocation {
        executable: PathBuf::from("/bin/sh"),
        arguments: vec!["-c".into(), script.into()],
        directory: PathBuf::from("/tmp"),
        environment: vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("FIXTURE_VALUE".into(), "a; echo wrong".into()),
        ],
        timeout: Duration::from_millis(100),
        output_limit: 1024,
    }
}
#[test]
fn captures_both_streams_and_nonzero_status_without_interpolation() {
    let mut call = invocation("printf '%s' \"$FIXTURE_VALUE\"; printf error >&2; exit 42");
    call.timeout = Duration::from_secs(2);
    let result = call.run().unwrap();
    assert_eq!(result.status.code(), Some(42));
    assert_eq!(result.stdout, b"a; echo wrong");
    assert_eq!(result.stderr, b"error");
}
#[test]
fn rejects_excess_output_without_deadlocking_either_pipe() {
    for script in ["head -c 1048576 /dev/zero", "head -c 1048576 /dev/zero >&2"] {
        let mut call = invocation(script);
        call.timeout = Duration::from_secs(2);
        assert!(matches!(call.run(), Err(Error::OutputLimit)));
    }
}
#[test]
fn timeout_escalates_for_a_command_ignoring_term() {
    let started = Instant::now();
    let result = invocation("trap '' TERM; while :; do :; done").run();
    assert!(matches!(result, Err(Error::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(3));
}
#[test]
fn invalid_settings_never_launch_tools() {
    let mut call = invocation("exit 0");
    call.executable = PathBuf::from("sh");
    assert!(matches!(call.run(), Err(Error::Invalid)));
    call.executable = PathBuf::from("/bin/sh");
    call.output_limit = 0;
    assert!(matches!(call.run(), Err(Error::Invalid)));
    call.output_limit = 1;
    call.timeout = Duration::ZERO;
    assert!(matches!(call.run(), Err(Error::Invalid)));
    call.timeout = Duration::from_secs(1);
    call.executable = PathBuf::from("/nonexistent/codetether-fixture");
    call.arguments = Vec::<OsString>::new();
    assert!(matches!(call.run(), Err(Error::Unavailable)));
}

#[test]
fn timeout_stops_descendants_in_the_command_group() {
    let marker = std::env::temp_dir().join(format!(
        "codetether-job-process-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut call = invocation("sh -c 'sleep 0.5; printf survived > \"$MARKER\"' & wait");
    call.environment
        .push(("MARKER".into(), marker.as_os_str().to_owned()));
    let result = call.run();
    std::thread::sleep(Duration::from_millis(600));
    let survived = marker.exists();
    let _ = std::fs::remove_file(&marker);
    assert!(matches!(result, Err(Error::Timeout)));
    assert!(!survived, "descendant survived its command-group deadline");
}
