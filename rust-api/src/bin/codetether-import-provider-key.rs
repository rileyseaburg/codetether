//! Operator utility: pinned-source import, preview by default, never overwrites.
use codetether_api::postgres::{
    provider_keys::import::{self, Import, Outcome},
    vault_status,
};
use std::{collections::BTreeMap, process::ExitCode};
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("provider-key import: {message}");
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
                    "Usage: codetether-import-provider-key --source /v1/MOUNT/data/a2a/users/USER/api-keys/PROVIDER?version=N --tenant TENANT --user USER --provider PROVIDER [--legacy-prefix a2a/users] [--apply]\nRequires CODETETHER_PROVIDER_VAULT_FILE. Preview by default. The operator explicitly assigns the legacy user to a tenant. Uses Vault service permissions, not an end-user session. Never overwrites a destination or deletes the source. No key bytes are accepted on the command line or printed."
                );
                return Ok(());
            }
            "--apply" if !apply => apply = true,
            "--source" | "--tenant" | "--user" | "--provider" | "--legacy-prefix" => {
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
        user: get("--user")?,
        provider: get("--provider")?,
        legacy_prefix: values
            .get("--legacy-prefix")
            .map_or("a2a/users", String::as_str),
        apply,
    };
    let store = vault_status::configured_store()
        .ok_or("missing or invalid CODETETHER_PROVIDER_VAULT_FILE")?;
    let receipt=import::run(&store,request,||true).map_err(|e| match e {
        codetether_api::vault::Error::Rejected(409)=>"destination already has different data or deletion history; nothing overwritten",
        codetether_api::vault::Error::Forbidden=>"source owner mismatch or access denied",
        codetether_api::vault::Error::Invalid=>"invalid source, owner, provider, or legacy record",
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
