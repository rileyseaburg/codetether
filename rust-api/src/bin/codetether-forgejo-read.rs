//! Harvester read-only evidence client; credentials never enter arguments.
use codetether_api::harvester_review::Config;
use std::{io::Write, process::ExitCode};
fn run() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-forgejo-read get /repos/OWNER/REPO/PATH\nRead-only, opaque Kubernetes/Vault authentication. Requires CODETETHER_REVIEW_VAULT_GATEWAY and CODETETHER_REVIEW_FORGEJO_GATEWAY loopback socket addresses, FORGEJO_REVIEW_API_BASE, VAULT_ROLE and VAULT_K8S_SA_JWT_PATH. VAULT_AUTH_MOUNT defaults to kubernetes; FORGEJO_REVIEW_CREDENTIAL_PATH defaults to kv/data/codetether/harvester/forgejo-review. Gateways verify upstream TLS; Forgejo gateway maps / to the exact configured API base. No redirects or retries. Responses limited to 20 MB; each request times out after 25 seconds."
        );
        return Ok(());
    }
    let [method, path] = args.as_slice() else {
        return Err("expected get and API path; use --help");
    };
    if method != "get" {
        return Err("only read-only get is supported");
    }
    let env = |name| std::env::var(name).map_err(|_| "missing review configuration");
    let config = Config {
        vault: env("CODETETHER_REVIEW_VAULT_GATEWAY")?
            .parse()
            .map_err(|_| "invalid Vault gateway")?,
        forgejo: env("CODETETHER_REVIEW_FORGEJO_GATEWAY")?
            .parse()
            .map_err(|_| "invalid Forgejo gateway")?,
        api_base: env("FORGEJO_REVIEW_API_BASE")?,
        auth_mount: std::env::var("VAULT_AUTH_MOUNT").unwrap_or_else(|_| "kubernetes".into()),
        role: env("VAULT_ROLE")?,
        jwt_path: env("VAULT_K8S_SA_JWT_PATH")?.into(),
        secret_path: std::env::var("FORGEJO_REVIEW_CREDENTIAL_PATH")
            .unwrap_or_else(|_| "kv/data/codetether/harvester/forgejo-review".into()),
    };
    let body = config.read(path)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&body)
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|_| "output unavailable")
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("codetether-forgejo-read: {e}");
            ExitCode::FAILURE
        }
    }
}
