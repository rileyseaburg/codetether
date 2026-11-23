//! Native control-plane entry point. Loopback only until deployment security is wired.
#[cfg(unix)]
mod startup;
use codetether_api::{
    app,
    http::{self, ServerConfig},
};
use std::{
    collections::BTreeMap,
    net::{SocketAddr, TcpListener},
    process::ExitCode,
    sync::{Arc, atomic::AtomicBool},
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("codetether-api: {error}");
            ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut address: SocketAddr = "127.0.0.1:8003".parse().expect("default address");
    let mut settings = BTreeMap::new();
    let mut probe_only = false;
    let mut migrate_only = false;
    let mut health_check = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "Usage: codetether-api [--listen IP:PORT] [--postgres-socket PATH | --postgres-address IP:PORT] [--postgres-user USER --postgres-database DB] [--postgres-password-env NAME] [--migrations DIR] [--migrate-only]\n       codetether-api --probe-only [--listen IP:PORT]\n\nApplies bundled migrations (or --migrations DIR) before opening the loopback listener. With no --postgres-* options, reads DATABASE_URL then A2A_DATABASE_URL. Explicit database options must be complete and override environment URLs. PostgreSQL uses local peer/trust authentication unless --postgres-password-env NAME explicitly requires SCRAM-SHA-256 with the password from that environment variable (printable ASCII only). TCP addresses must be loopback; no TLS. --migrate-only exits after migrations. --probe-only skips database setup for transport diagnostics.\n/health/live is liveness; /health and /health/ready remain 503 until services are wired."
                );
                println!("\nUse --check-live or --check-ready with --listen IP:PORT to check an existing loopback server without database or identity configuration.");
                println!("\nAPI startup requires KEYCLOAK_ISSUER, KEYCLOAK_REALM, KEYCLOAK_AUDIENCE, CODETETHER_JWKS_FILE, CODETETHER_JWKS_VALID_UNTIL (UTC epoch seconds), and CODETETHER_POLICY_DATA_FILE. OPA_ADDR defaults to 127.0.0.1:8181. --migrate-only and --probe-only do not require API authentication configuration.");
                return Ok(());
            }
            "--listen" => {
                address = args
                    .next()
                    .ok_or("--listen requires IP:PORT")?
                    .parse()
                    .map_err(|_| "invalid listen address")?
            }
            "--probe-only" if !probe_only => probe_only = true,
            "--check-live" if health_check.is_none() => health_check = Some("/health/live"),
            "--check-ready" if health_check.is_none() => health_check = Some("/health/ready"),
            "--migrate-only" if !migrate_only => migrate_only = true,
            "--postgres-socket"
            | "--postgres-address"
            | "--postgres-user"
            | "--postgres-database"
            | "--postgres-password-env"
            | "--migrations" => {
                let value = args.next().ok_or("database option requires a value")?;
                if value.is_empty()
                    || value.starts_with("--")
                    || settings.insert(arg, value).is_some()
                {
                    return Err("invalid or duplicate database option".into());
                }
            }
            _ => return Err("unknown argument; use --help".into()),
        }
    }
    if !address.ip().is_loopback() {
        return Err(
            "only loopback listeners are enabled until identity and deployment security are wired"
                .into(),
        );
    }
    if let Some(path) = health_check {
        if probe_only || migrate_only || !settings.is_empty() || address.port() == 0 {
            return Err("health checks require a nonzero loopback address and cannot include server or database options".into());
        }
        let response = http::client::LocalClient::new(address, std::time::Duration::from_secs(2))
            .map_err(|_| "invalid health-check address")?
            .get_json(path)
            .map_err(|_| "health-check endpoint unavailable")?;
        return if response.status == 200 { Ok(()) } else { Err("health-check endpoint is not healthy".into()) };
    }
    if probe_only {
        if migrate_only || !settings.is_empty() {
            return Err(
                "--probe-only cannot be combined with database options or --migrate-only".into(),
            );
        }
    } else {
        if migrate_only {
            migrate(&settings)?;
            return Ok(());
        }
        return serve_application(&settings, address);
    }
    let listener = TcpListener::bind(address).map_err(|e| format!("bind failed: {e}"))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("listener address: {e}"))?;
    eprintln!("Rust API listening on http://{bound}; readiness is not yet available");
    http::serve(
        listener,
        ServerConfig::default(),
        Arc::new(AtomicBool::new(false)),
        app::handle,
    )
    .map_err(|e| format!("server stopped: {e}"))
}

#[cfg(unix)]
fn database_config(settings: &BTreeMap<String, String>) -> Result<codetether_api::postgres::usage::Config, String> {
    use codetether_api::postgres;
    use std::time::Duration;
    if !settings.keys().any(|key| key.starts_with("--postgres-")) {
        return postgres::usage::Config::from_database_environment(Duration::from_secs(60))
            .map_err(|_| "DATABASE_URL or A2A_DATABASE_URL must contain a supported local PostgreSQL URL (or supply explicit --postgres-* options)".into());
    }
    let get = |key: &str| {
        settings.get(key).map(String::as_str).ok_or_else(|| {
            format!("{key} is required (or use --probe-only for transport diagnostics)")
        })
    };
    let socket = settings.get("--postgres-socket");
    let address = settings.get("--postgres-address");
    if socket.is_some() == address.is_some() {
        return Err("exactly one of --postgres-socket or --postgres-address is required".into());
    }
    let address = address
        .map(|s| {
            s.parse::<SocketAddr>()
                .map_err(|_| "invalid PostgreSQL address")
        })
        .transpose()?;
    if address.is_some_and(|a| !a.ip().is_loopback() || a.port() == 0) {
        return Err("PostgreSQL TCP requires a nonzero loopback address".into());
    }
    let user = get("--postgres-user")?;
    let database = get("--postgres-database")?;
    let password = settings.get("--postgres-password-env").map(|name| {
        if name.is_empty() || name.len()>128
            || !name.bytes().enumerate().all(|(i,b)| b==b'_' || b.is_ascii_alphabetic() || (i>0 && b.is_ascii_digit())) {
            return Err("invalid PostgreSQL password environment variable name");
        }
        std::env::var(name).map_err(|_| "PostgreSQL password environment variable is unset or not UTF-8")
    }).transpose()?;

    Ok(postgres::usage::Config {
        endpoint: match address {
            Some(address) => postgres::usage::Endpoint::Tcp(address),
            None => postgres::usage::Endpoint::Unix(socket.expect("validated socket").into()),
        },
        password: password.map(postgres::usage::Password::new).transpose()
            .map_err(|_| "invalid PostgreSQL password (printable ASCII required)")?,
        user: user.into(),
        database: database.into(),
        timeout: Duration::from_secs(60),
    })

}

#[cfg(unix)]
fn migrate(settings: &BTreeMap<String, String>) -> Result<(), String> {
    migrate_database(settings, &database_config(settings)?)
}

#[cfg(unix)]
fn migrate_database(settings: &BTreeMap<String, String>, config: &codetether_api::postgres::usage::Config) -> Result<(), String> {
    use codetether_api::{migrations, postgres};
    use std::path::Path;
    // Validate and load the entire plan before connecting or mutating the database.
    let plan = match settings.get("--migrations") {
        Some(directory) => migrations::discover(Path::new(directory))
            .map_err(|error| format!("migration discovery failed: {error:?}"))?,
        None => migrations::bundled(),
    };

    let connection = postgres::migrations::Database::from_config(config)
        .map_err(|error| format!("migration connection failed: {error:?}"))?;
    let report = migrations::run(connection, &plan)
        .map_err(|error| format!("database migration failed: {error:?}"))?;
    eprintln!(
        "Database migrations complete: {} applied, {} skipped",
        report.applied.len(),
        report.skipped.len()
    );
    Ok(())
}

#[cfg(unix)]
fn serve_application(settings: &BTreeMap<String, String>, address: SocketAddr) -> Result<(), String> {
    let database = database_config(settings)?;
    let application = startup::Application::load()?;
    let publication = codetether_api::forgejo::config::Config::from_environment()?;
    let emails = codetether_api::postgres::email_config::Config::from_environment()?;
    let webhooks = codetether_api::postgres::webhook_config::Config::from_environment()?;
    migrate_database(settings, &database)?;
    let runtime = application.runtime(database)?;
    let listener = TcpListener::bind(address).map_err(|e| format!("bind failed: {e}"))?;
    let bound = listener.local_addr().map_err(|e| format!("listener address: {e}"))?;
    eprintln!("Rust API listening on http://{bound}; full-system readiness remains unavailable");
    runtime.serve_with_workers(listener, ServerConfig::default(), Arc::new(AtomicBool::new(false)), publication, webhooks, emails)
        .map_err(|e| format!("server stopped: {e}"))
}

#[cfg(not(unix))]
fn serve_application(_: &BTreeMap<String, String>, _: SocketAddr) -> Result<(), String> {
    Err("application startup currently requires Unix".into())
}

#[cfg(not(unix))]
fn migrate(_: &BTreeMap<String, String>) -> Result<(), String> {
    Err("native database startup currently requires Unix sockets".into())
}
