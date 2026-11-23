#[cfg(target_os = "linux")]
fn run() -> std::process::ExitCode {
    use codetether_api::{
        job_bootstrap::Config,
        json::{self, Object, Value},
    };
    use std::{
        collections::BTreeMap, fs, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf,
        process::ExitCode,
    };
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-job-bootstrap\n\nReads JOB_WORKSPACE_ID, JOB_GIT_URL, JOB_GIT_BRANCH, JOB_TARGET_BRANCH, CODETETHER_SERVER, optional JOB_BASE_BRANCH and JOB_EXPECTED_HEAD. JOB_CLONE_TIMEOUT_SECONDS defaults to 3000 and JOB_HOOK_INSTALL_TIMEOUT_SECONDS to 900 (both 1..3600). JOB_WORKSPACE_ROOT defaults to /var/lib/codetether/repos. JOB_BOOTSTRAP_RESULT_PATH defaults to /tmp/job-result.json. Requires Git, GNU timeout/df, Bash and repository-declared hook tools. Never replaces an existing workspace."
        );
        return ExitCode::SUCCESS;
    }
    if !args.is_empty() {
        eprintln!("codetether-job-bootstrap: unexpected arguments");
        return ExitCode::FAILURE;
    }
    let failure = |message: &str| {
        Value::Object(Object::from([(
            "diagnostic".into(),
            Value::String(message.into()),
        )]))
    };
    let environment: Result<BTreeMap<String, String>, ()> = std::env::vars_os()
        .map(|(k, v)| {
            Ok((
                k.into_string().map_err(|_| ())?,
                v.into_string().map_err(|_| ())?,
            ))
        })
        .collect();
    let prepared = environment
        .map_err(|_| "workspace_bootstrap_failed")
        .and_then(Config::new)
        .and_then(|c| c.prepare());
    let mut success = prepared.is_ok();
    let mut result = prepared.unwrap_or_else(failure);
    let path = PathBuf::from(
        std::env::var_os("JOB_BOOTSTRAP_RESULT_PATH")
            .unwrap_or_else(|| "/tmp/job-result.json".into()),
    );
    let write = || -> std::io::Result<()> {
        if !path.is_absolute() || path.file_name().is_none() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| std::io::ErrorKind::Other)?
            .as_nanos();
        let temporary = parent.join(format!(
            ".codetether-bootstrap-{}-{nonce}",
            std::process::id()
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let written = (|| {
            writeln!(file, "{}", json::encode(&result))?;
            file.sync_all()?;
            fs::rename(&temporary, &path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    };
    if write().is_err() {
        success = false;
        result = failure("workspace_result_write_failed");
    }
    println!("{}", json::encode(&result));
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    {
        run()
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("codetether-job-bootstrap requires Linux");
        std::process::ExitCode::FAILURE
    }
}
