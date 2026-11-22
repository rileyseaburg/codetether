//! Native control-plane entry point. Loopback only until deployment security is wired.
use codetether_api::{
    app,
    http::{self, ServerConfig},
};
use std::{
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
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "Usage: codetether-api [--listen IP:PORT]\n\nNative migration runtime (loopback only).\n/health/live is liveness; /health and /health/ready remain 503 until services are wired."
                );
                return Ok(());
            }
            "--listen" => {
                address = args
                    .next()
                    .ok_or("--listen requires IP:PORT")?
                    .parse()
                    .map_err(|_| "invalid listen address")?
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
