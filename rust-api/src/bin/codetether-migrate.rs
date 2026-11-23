//! Standalone migration command; no API identity configuration is required.
fn main() -> std::process::ExitCode {
    #[cfg(unix)]
    let result = codetether_api::migration_cli::run(std::env::args().skip(1).collect());
    #[cfg(not(unix))]
    let result: Result<(), String> = Err("migration transport currently requires Unix".into());
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("codetether-migrate: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
