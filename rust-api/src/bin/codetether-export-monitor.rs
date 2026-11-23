//! Atomic publication of bounded-memory native monitoring exports.
use codetether_api::{
    ids::Uuid,
    postgres::{
        monitor_export::{self, Format},
        usage::Config,
    },
};
use std::{
    fs::{self, OpenOptions},
    path::Path,
    process::ExitCode,
    time::Duration,
};
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("monitor export: {e}");
            ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), &'static str> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-export-monitor TENANT OUTPUT [--csv] [--limit N]\nExports one tenant from a consistent PostgreSQL snapshot. All messages by default; JSON by default. Requires DATABASE_URL or A2A_DATABASE_URL and completed migrations. Privileged database operator utility. Destination must not exist. Output is staged privately and published only on success. Never overwrites an existing file. No payloads or credentials are printed."
        );
        return Ok(());
    }
    if args.len() < 2 {
        return Err("missing tenant or output; use --help");
    }
    let mut format = Format::Json;
    let mut csv = false;
    let mut limit = None;
    let mut options = args[2..].iter();
    while let Some(arg) = options.next() {
        match arg.as_str() {
            "--csv" if !csv => {
                csv = true;
                format = Format::Csv
            }
            "--limit" if limit.is_none() => {
                limit = Some(
                    options
                        .next()
                        .ok_or("missing limit")?
                        .parse::<u64>()
                        .map_err(|_| "invalid limit")?,
                );
                if limit == Some(0) {
                    return Err("limit must be positive");
                }
            }
            _ => return Err("invalid or duplicate option"),
        }
    }
    let destination = Path::new(&args[1]);
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if destination.file_name().is_none()
        || destination
            .try_exists()
            .map_err(|_| "cannot inspect destination")?
    {
        return Err("destination must be a new file");
    }
    let url = match std::env::var("DATABASE_URL") {
        Ok(v) if !v.is_empty() => v,
        Ok(_) | Err(std::env::VarError::NotPresent) => {
            std::env::var("A2A_DATABASE_URL").map_err(|_| "database URL required")?
        }
        Err(_) => return Err("invalid database URL"),
    };
    let config = Config::from_url(&url, Duration::from_secs(15))
        .map_err(|_| "invalid or unsupported database URL")?;
    let temporary = parent.join(format!(
        ".codetether-monitor-{}.tmp",
        Uuid::generate()
            .map_err(|_| "cannot create export identity")?
            .simple()
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|_| "cannot create staged export")?;
    let result = (|| {
        let receipt =
            monitor_export::write(&config, &args[0], format, limit, &mut file, |_| Ok(()))
                .map_err(|_| "export failed; no destination published")?;
        file.sync_all().map_err(|_| "cannot sync export")?;
        // hard_link atomically creates a new directory entry and cannot replace
        // a destination created concurrently, unlike rename on Unix.
        fs::hard_link(&temporary, destination)
            .map_err(|_| "cannot publish export; destination may already exist")?;
        Ok(receipt)
    })();
    drop(file);
    let _ = fs::remove_file(&temporary);
    let receipt = result?;
    println!(
        "Exported {} of {} messages",
        receipt.messages, receipt.total
    );
    Ok(())
}
