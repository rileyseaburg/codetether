//! Import explicit legacy monitoring exports without a Python runtime.
use codetether_api::postgres::{monitor_import, usage::Config};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    process::ExitCode,
    time::Duration,
};
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("monitor import: {e}");
            ExitCode::FAILURE
        }
    }
}
// read_until alone allows a malicious or damaged line to allocate without bound.
fn records(
    reader: impl Read,
    mut apply: impl FnMut(&str) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let mut reader = BufReader::new(reader);
    loop {
        let mut line = Vec::new();
        let count = reader
            .by_ref()
            .take(1048575)
            .read_until(b'\n', &mut line)
            .map_err(|_| "cannot read archive")?;
        if count == 0 {
            return Ok(());
        }
        if line.len() >= 1048575 {
            return Err("archive record exceeds bounded import size");
        }
        let line = std::str::from_utf8(&line)
            .map_err(|_| "archive is not UTF-8")?
            .trim();
        if line.is_empty() {
            continue;
        }
        // One object per line. Arrays/envelopes are intentionally not flattened.
        if !matches!(
            codetether_api::json::parse(line),
            Ok(codetether_api::json::Value::Object(_))
        ) {
            return Err("expected one message object per line");
        }
        apply(&format!("[{line}]"))?;
    }
}
fn run() -> Result<(), &'static str> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-import-monitor TENANT EXPORT [--apply] [--json-lines]\nReads DATABASE_URL (or A2A_DATABASE_URL). Run database migrations first. Preview by default. Operator explicitly assigns all exported messages to TENANT; source ownership is not inferred. Default: JSON message array or legacy envelope, at most 1 MiB and 1000 messages, atomic per file. --json-lines: one message object per line, bounded memory, atomic per record; earlier records remain committed if a later record fails. Preview validates each record independently against current database state. Identical imports are repeatable; conflicting IDs are never overwritten. Source is never changed. Prints counts only. Uses native Unix-socket or loopback PostgreSQL transport."
        );
        return Ok(());
    }
    if args.len() < 2 {
        return Err("invalid arguments; use --help");
    }
    let (tenant, path) = (&args[0], &args[1]);
    let mut apply = false;
    let mut json_lines = false;
    for flag in &args[2..] {
        match flag.as_str() {
            "--apply" if !apply => apply = true,
            "--json-lines" if !json_lines => json_lines = true,
            _ => return Err("invalid or duplicate option; use --help"),
        }
    }
    let file = File::open(path).map_err(|_| "cannot open export")?;
    let url = match std::env::var("DATABASE_URL") {
        Ok(v) if !v.is_empty() => v,
        Ok(_) | Err(std::env::VarError::NotPresent) => std::env::var("A2A_DATABASE_URL")
            .map_err(|_| "DATABASE_URL or A2A_DATABASE_URL is required")?,
        Err(_) => return Err("invalid DATABASE_URL"),
    };
    let config = Config::from_url(&url, Duration::from_secs(15))
        .map_err(|_| "invalid or unsupported database URL")?;
    let mut inserted = 0;
    let mut existing = 0;
    let mut import = |source: &str| {
        let receipt=monitor_import::run(&config,tenant,source,apply,|_|Ok(())).map_err(|_|"import failed, conflicted, or outcome uncertain; earlier JSON-lines records may be committed; source unchanged; retrying identical data is safe")?.ok_or("tenant does not exist")?;
        inserted += receipt.inserted;
        existing += receipt.existing;
        Ok(())
    };
    if json_lines {
        records(file, &mut import)?;
    } else {
        let mut source = String::new();
        file.take(1048577)
            .read_to_string(&mut source)
            .map_err(|_| "cannot read UTF-8 export")?;
        if source.len() > 1048576 {
            return Err("export exceeds 1 MiB; use bounded message arrays or --json-lines");
        }
        import(&source)?;
    }
    println!(
        "{}: {inserted} new messages, {existing} identical messages",
        if apply { "applied" } else { "preview" }
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::records;
    #[test]
    fn reads_crlf_blank_and_final_unterminated_records() {
        let mut seen = Vec::new();
        records(&b"\n{\"id\":\"a\"}\r\n \n{\"id\":\"b\"}"[..], |s| {
            seen.push(s.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, ["[{\"id\":\"a\"}]", "[{\"id\":\"b\"}]"]);
    }
    #[test]
    fn bounded_and_failed_records_stop_processing() {
        assert!(records(&vec![b'x'; 1048575][..], |_| panic!()).is_err());
        assert!(records(&b"\xff\n"[..], |_| panic!()).is_err());
        assert!(records(&b"[]\n"[..], |_| panic!()).is_err());
        assert!(records(&b"{},{}\n"[..], |_| panic!()).is_err());
        let mut calls = 0;
        assert!(
            records(&b"{}\n{}\n"[..], |_| {
                calls += 1;
                Err("failed")
            })
            .is_err()
        );
        assert_eq!(calls, 1);
    }
}
