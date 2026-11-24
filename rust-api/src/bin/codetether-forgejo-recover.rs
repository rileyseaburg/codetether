//! Explicit, dry-run-first access to native Forgejo legacy recovery.
use codetether_api::{
    http::client::LocalClient,
    json::{self, Object, Value},
    postgres::forgejo_recovery_http::PATH,
};
use std::{fs::File, io::Read, net::SocketAddr, process::ExitCode, time::Duration};
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("Forgejo recovery: {reason}");
            ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), &'static str> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-forgejo-recover DELIVERY_KEY --token-file PATH [--address IP:PORT] [--enqueue]\nDry run by default. Calls the existing Rust API (default 127.0.0.1:8003); never starts workers or connects directly to PostgreSQL. --enqueue explicitly commits a native receipt. The API requires issue repository enrollment and caller workspace permissions. Token contents are not printed. Transport is loopback-only. A failed enqueue may have committed: inspect or repeat the dry run before retrying."
        );
        return Ok(());
    }
    let key = args
        .first()
        .filter(|s| {
            !s.starts_with('-')
                && s.contains('#')
                && s.len() <= 2048
                && !s.chars().any(char::is_control)
        })
        .ok_or("delivery key required; use --help")?;
    let mut address: Option<SocketAddr> = None;
    let mut token_path = None;
    let mut enqueue = false;
    let mut options = args[1..].iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--enqueue" if !enqueue => enqueue = true,
            "--address" if address.is_none() => {
                address = Some(
                    options
                        .next()
                        .ok_or("address missing")?
                        .parse()
                        .map_err(|_| "invalid address")?,
                )
            }
            "--token-file" if token_path.is_none() => {
                token_path = Some(options.next().ok_or("token file missing")?)
            }
            _ => return Err("invalid or duplicate option"),
        }
    }
    let address = address.unwrap_or_else(|| "127.0.0.1:8003".parse().expect("default address"));
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("nonzero loopback address required");
    }
    let mut token = String::new();
    File::open(token_path.ok_or("--token-file is required")?)
        .map_err(|_| "cannot open token file")?
        .take(4097)
        .read_to_string(&mut token)
        .map_err(|_| "cannot read token file")?;
    if token.len() > 4096 {
        return Err("token file too large");
    }
    let client = LocalClient::new(address, Duration::from_secs(120))
        .map_err(|_| "invalid endpoint")?
        .with_bearer(token.trim())
        .map_err(|_| "invalid token file")?;
    let body = json::encode(&Value::Object(Object::from([
        ("delivery_key".into(), Value::String(key.clone())),
        ("enqueue".into(), Value::Bool(enqueue)),
    ])));
    let response = client
        .post_json(PATH, body.as_bytes())
        .map_err(|_| "request failed; enqueue outcome may be unknown")?;
    if response.status != 200 {
        return Err("API rejected recovery; inspect server diagnostics before retrying enqueue");
    }
    let Ok(Value::Object(fields)) = std::str::from_utf8(&response.body)
        .map_err(|_| ())
        .and_then(|s| json::parse(s).map_err(|_| ()))
    else {
        return Err("invalid recovery response");
    };
    if fields.len() != 4
        || !matches!(fields.get("eligible"), Some(Value::Bool(_)))
        || !matches!(fields.get("queued"), Some(Value::Bool(_)))
        || !matches!(fields.get("reason"),Some(Value::String(s)) if s.len()<=128)
        || !matches!(fields.get("delivery_key"),Some(Value::String(s)) if s.len()<=2048)
    {
        return Err("invalid recovery response");
    }
    println!("{}", json::encode(&Value::Object(fields)));
    Ok(())
}
