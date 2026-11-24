//! Operator-owned redirect configuration; never embeds admin credentials.
use codetether_api::{http::client::LocalClient, json, keycloak_redirects};
use std::{io::Read, process::ExitCode, time::Duration};
fn run() -> Result<(), &'static str> {
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-keycloak-redirects [--apply] REALM CLIENT_ID ORIGIN...\nAdds ORIGIN/api/auth/* and ORIGIN while preserving existing configuration. Without --apply only prints the proposed URI arrays. Requires KEYCLOAK_ADMIN_GATEWAY (loopback socket address of TLS-verifying gateway) and KEYCLOAK_ADMIN_TOKEN_FILE (short-lived administrator bearer token). Serialize edits to this client. No automatic retries; inspect state after an uncertain write."
        );
        return Ok(());
    }
    let apply = args.first().is_some_and(|s| s == "--apply");
    if apply {
        args.remove(0);
    }
    if args.len() < 3 {
        return Err("expected realm, client and origins; use --help");
    }
    let address = std::env::var("KEYCLOAK_ADMIN_GATEWAY")
        .map_err(|_| "KEYCLOAK_ADMIN_GATEWAY is required")?
        .parse()
        .map_err(|_| "invalid admin gateway")?;
    let client = LocalClient::new(address, Duration::from_secs(25))
        .map_err(|_| "admin gateway must be loopback")?;
    let file = std::env::var_os("KEYCLOAK_ADMIN_TOKEN_FILE")
        .ok_or("KEYCLOAK_ADMIN_TOKEN_FILE is required")?;
    let mut token = String::new();
    std::fs::File::open(file)
        .map_err(|_| "admin token unavailable")?
        .take(4097)
        .read_to_string(&mut token)
        .map_err(|_| "invalid admin token")?;
    if token.len() > 4096 {
        return Err("admin token exceeds limit");
    }
    let client = client
        .with_bearer(token.trim())
        .map_err(|_| "invalid admin token")?;
    let report = keycloak_redirects::update(&client, &args[0], &args[1], &args[2..], apply)?;
    println!("{}", json::encode(&json::Value::Object(report)));
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("codetether-keycloak-redirects: {e}");
            ExitCode::FAILURE
        }
    }
}
