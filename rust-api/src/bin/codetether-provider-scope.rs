//! Render the exact namespace/policy for one explicitly assigned worker owner.
use codetether_api::{
    json::{self, Value},
    postgres::provider_keys::worker_scope,
};
use std::process::ExitCode;
fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] {
        println!(
            "Usage: codetether-provider-scope TENANT USER [MOUNT]\nOutputs JSON with VAULT_MOUNT, VAULT_SECRETS_PATH, and a read-only Vault policy. Default mount: secret. Does not install a policy or issue a token. Assign the policy only to a workload authorized for that tenant/user."
        );
        return ExitCode::SUCCESS;
    }
    if !(2..=3).contains(&args.len()) {
        eprintln!("expected TENANT USER [MOUNT]; use --help");
        return ExitCode::FAILURE;
    }
    match worker_scope(
        &args[0],
        &args[1],
        args.get(2).map_or("secret", String::as_str),
    ) {
        Ok(scope) => {
            println!("{}", json::encode(&Value::Object(scope)));
            ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!("invalid tenant, user, or mount");
            ExitCode::FAILURE
        }
    }
}
