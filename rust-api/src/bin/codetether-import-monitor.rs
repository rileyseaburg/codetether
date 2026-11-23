//! Import an explicit legacy monitoring JSON export without a Python runtime.
use codetether_api::postgres::{monitor_import, usage::Config};
use std::{fs::File, io::Read, process::ExitCode, time::Duration};
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("monitor import: {e}");
            ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), &'static str> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-import-monitor TENANT EXPORT.json [--apply]\nReads DATABASE_URL (or A2A_DATABASE_URL). Run database migrations first. Preview by default. Operator explicitly assigns all exported messages to TENANT; source ownership is not inferred. Accepts a JSON message array or legacy export object with messages. Limit: 1 MiB, 1000 messages per file. Entire file is atomic; identical imports are repeatable, conflicting IDs are never overwritten. Source file is never changed. Prints counts only. Uses native Unix-socket or loopback PostgreSQL transport."
        );
        return Ok(());
    }
    let (tenant, path, apply) = match args.as_slice() {
        [tenant, path] => (tenant, path, false),
        [tenant, path, flag] if flag == "--apply" => (tenant, path, true),
        _ => return Err("invalid arguments; use --help"),
    };
    let mut source = String::new();
    File::open(path)
        .map_err(|_| "cannot open export")?
        .take(1048577)
        .read_to_string(&mut source)
        .map_err(|_| "cannot read UTF-8 export")?;
    if source.len() > 1048576 {
        return Err("export exceeds 1 MiB; split into smaller message arrays");
    }
    let url = match std::env::var("DATABASE_URL") {
        Ok(v) if !v.is_empty() => v,
        Ok(_) | Err(std::env::VarError::NotPresent) => std::env::var("A2A_DATABASE_URL")
            .map_err(|_| "DATABASE_URL or A2A_DATABASE_URL is required")?,
        Err(_) => return Err("invalid DATABASE_URL"),
    };
    let config = Config::from_url(&url, Duration::from_secs(15))
        .map_err(|_| "invalid or unsupported database URL")?;
    let receipt=monitor_import::run(&config,tenant,&source,apply,|_|Ok(())).map_err(|_|"import failed, conflicted, or outcome uncertain; source unchanged; retrying identical data is safe")?.ok_or("tenant does not exist")?;
    println!(
        "{}: {} new messages, {} identical messages",
        if receipt.applied {
            "applied"
        } else {
            "preview"
        },
        receipt.inserted,
        receipt.existing
    );
    Ok(())
}
