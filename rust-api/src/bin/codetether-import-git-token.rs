//! Operator utility: pinned-source import, preview by default, never overwrites.
use codetether_api::{
    git_credentials::{
        Error,
        import::{self, Import, Outcome},
    },
    postgres::vault_status,
};
use std::{collections::BTreeMap, process::ExitCode};
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("git-token import: {message}");
            ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), &'static str> {
    let mut args = std::env::args().skip(1);
    let mut values = BTreeMap::new();
    let mut apply = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "Usage: codetether-import-git-token --source /v1/MOUNT/data/codetether/git/WORKSPACE?version=N --tenant TENANT --workspace WORKSPACE --git-url HTTPS_URL [--apply]\nRequires CODETETHER_GIT_VAULT_FILE. Preview by default. The operator explicitly assigns the legacy workspace token to a tenant and exact remote. Uses Vault service permissions, not an end-user session. Never overwrites a destination or deletes the source. No token bytes are accepted on the command line or printed. GitHub App records must use the native signing configuration instead."
                );
                return Ok(());
            }
            "--apply" if !apply => apply = true,
            "--source" | "--tenant" | "--workspace" | "--git-url" => {
                let value = args.next().ok_or("missing flag value")?;
                if values.insert(arg, value).is_some() {
                    return Err("duplicate flag");
                }
            }
            _ => return Err("unknown or duplicate flag; use --help"),
        }
    }
    let get = |key| {
        values
            .get(key)
            .map(String::as_str)
            .ok_or("missing required flag; use --help")
    };
    let request = Import {
        source_version: get("--source")?,
        tenant: get("--tenant")?,
        workspace: get("--workspace")?,
        git_url: get("--git-url")?,
        apply,
    };
    let store = vault_status::configured_store_for("CODETETHER_GIT_VAULT_FILE")
        .ok_or("missing or invalid CODETETHER_GIT_VAULT_FILE")?;
    let receipt=import::run(&store,request,||true).map_err(|e| match e {
        Error::Vault(codetether_api::vault::Error::Rejected(409))=>"destination already has different data or deletion history; nothing overwritten",
        Error::Forbidden | Error::Vault(codetether_api::vault::Error::Forbidden)=>"source owner mismatch or access denied",
        Error::Invalid | Error::Vault(codetether_api::vault::Error::Invalid)=>"invalid source, mapping, or legacy PAT/OAuth record",
        _=>"Vault operation failed or outcome uncertain; source was not deleted; inspect destination before retrying",
    })?;
    let status = match receipt.outcome {
        Outcome::Preview => "preview: validated; no write performed",
        Outcome::Imported => "imported and verified",
        Outcome::AlreadyPresent => "identical import already present",
    };
    println!("{status}\ndestination: {}", receipt.destination);
    Ok(())
}
