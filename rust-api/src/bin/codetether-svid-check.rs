//! Verify a SPIRE JWT-SVID using the same trusted bundle verifier as the API.
use codetether_api::identity::{spiffe::SpiffeId, spiffe_bundle_file::BundleFile};
use std::{
    path::PathBuf,
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

fn required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{name} is required"))
}
fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-svid-check\n\nReads SVID, SPIFFE_BUNDLE_FILE (absolute path), SPIFFE_BUNDLE_VALID_UNTIL (UTC epoch seconds), SPIFFE_TRUST_DOMAIN, SPIFFE_AUDIENCE, and SPIFFE_EXPECTED_ID from the environment. SPIFFE_ISSUER is optional. Verifies identity only; API worker authorization also requires durable tenant and worker bindings. Never pass tokens as arguments."
        );
        return Ok(());
    }
    if !args.is_empty() {
        return Err("unknown argument; use --help".into());
    }
    let expected = SpiffeId::parse(&required("SPIFFE_EXPECTED_ID")?)
        .map_err(|_| "invalid SPIFFE_EXPECTED_ID")?;
    let issuer = match std::env::var("SPIFFE_ISSUER") {
        Ok(value) if !value.is_empty() => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        _ => return Err("invalid SPIFFE_ISSUER".into()),
    };
    let bundle = BundleFile::new(
        PathBuf::from(required("SPIFFE_BUNDLE_FILE")?),
        required("SPIFFE_TRUST_DOMAIN")?,
        required("SPIFFE_AUDIENCE")?,
        issuer,
        required("SPIFFE_BUNDLE_VALID_UNTIL")?
            .parse()
            .map_err(|_| "invalid SPIFFE_BUNDLE_VALID_UNTIL")?,
    )
    .map_err(|_| "trusted bundle configuration is unavailable or invalid")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is invalid")?
        .as_secs();
    let now = i64::try_from(now).map_err(|_| "system clock is out of range")?;
    let token = required("SVID")?;
    let verified = bundle
        .verify(token.trim(), now)
        .map_err(|_| "JWT-SVID verification failed")?;
    if verified.id().uri() != expected.uri() {
        return Err("JWT-SVID does not match SPIFFE_EXPECTED_ID".into());
    }
    println!("validated spiffe_id={}", verified.id().uri());
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("codetether-svid-check: {error}");
            ExitCode::FAILURE
        }
    }
}
