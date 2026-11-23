#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use codetether_api::{
        job_supervisor::audit::audit,
        json::{self, Object, Value},
    };
    use std::{
        path::Path,
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-job-audit WORKSPACE TIMEOUT_MS\nRead-only local Git evidence. Timeout: 1..3600000 milliseconds. Cached refs do not prove remote durability."
        );
        return std::process::ExitCode::SUCCESS;
    }
    let result = (|| {
        if args.len() != 2 {
            return Err("audit_configuration_invalid");
        }
        let millis = args[1]
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| (1..=3_600_000).contains(n))
            .ok_or("audit_configuration_invalid")?;
        audit(
            Path::new(&args[0]),
            Instant::now() + Duration::from_millis(millis),
            &AtomicBool::new(false),
        )
    })();
    let mut fields = Object::from([
        ("workspace_clean".into(), Value::Null),
        ("stash_empty".into(), Value::Null),
        ("unpushed".into(), Value::Null),
        ("local_branch_heads".into(), Value::Null),
        ("cleanup_eligible".into(), Value::Bool(false)),
    ]);
    let success = result.is_ok();
    let diagnostic = match result {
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
        Err(code) => code,
    };
    fields.insert("audit_diagnostic".into(), Value::String(diagnostic.into()));
    println!("{}", json::encode(&Value::Object(fields)));
    if success {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("codetether-job-audit requires Linux");
    std::process::ExitCode::FAILURE
}
