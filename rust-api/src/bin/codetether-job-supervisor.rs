#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use codetether_api::{job_supervisor::runtime, json};
    use std::{
        collections::BTreeMap,
        os::unix::process::CommandExt,
        process::{Command, ExitCode},
    };
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-job-supervisor\nRuns one targeted worker until its API task finishes. Reads JOB_TASK_ID, JOB_WORKER_NAME, CODETETHER_SERVER, CODETETHER_TOKEN or CODETETHER_SVID_PATH, and JOB_DEADLINE_SECONDS. Currently requires literal loopback HTTP. JOB_WORKER_EXECUTABLE defaults to /usr/local/bin/codetether; JOB_WORKING_DIRECTORY to /work; JOB_WORKSPACE_ROOT to /var/lib/codetether/repos. Optional JOB_PRIVATE_LOG_PATH captures private output. JOB_RESULT_PATH defaults to /tmp/job-result.json."
        );
        return ExitCode::SUCCESS;
    }
    if args.is_empty() {
        if let Ok(executable) = std::env::current_exe() {
            let _ = Command::new("/usr/bin/env")
                .args(["--default-signal=INT,TERM,CHLD", "--block-signal=INT,TERM"])
                .arg(executable)
                .arg("--signals-ready")
                .exec();
        }
        println!(
            "{}",
            json::encode(&runtime::failure("job_signal_setup_failed").metadata)
        );
        return ExitCode::FAILURE;
    }
    let env: Result<BTreeMap<String, String>, ()> = std::env::vars_os()
        .map(|(k, v)| {
            Ok((
                k.into_string().map_err(|_| ())?,
                v.into_string().map_err(|_| ())?,
            ))
        })
        .collect();
    let report = if args != ["--signals-ready"] {
        runtime::failure("job_configuration_invalid")
    } else {
        env.map(runtime::run)
            .unwrap_or_else(|_| runtime::failure("job_configuration_invalid"))
    };
    println!("{}", json::encode(&report.metadata));
    ExitCode::from(report.exit_code)
}
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("codetether-job-supervisor requires Linux");
    std::process::ExitCode::FAILURE
}
