#![cfg(unix)]
use std::process::Command;

#[test]
fn invalid_environment_urls_fail_without_exposing_credentials() {
    for url in [
        "postgresql://u:synthetic-secret@192.0.2.1/db",
        "postgresql://u:synthetic-secret@localhost/db?sslmode=require",
        "postgresql://u:synthetic-secret@localhost/db?host=elsewhere",
        "postgresql://u:synthetic-secret@localhost/%00",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_codetether-api"))
            .arg("--migrate-only")
            .env("DATABASE_URL", url)
            .env("A2A_DATABASE_URL", "postgres://u@127.0.0.1:1/db")
            .output()
            .unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("supported local PostgreSQL URL"));
        assert!(!error.contains("synthetic-secret"));
        assert!(!error.contains(url));
        assert!(
            !error.contains("migration connection failed"),
            "must not fall back to the second URL"
        );
    }
}
#[test]
fn explicit_database_options_are_not_filled_from_environment() {
    let output = Command::new(env!("CARGO_BIN_EXE_codetether-api"))
        .args(["--migrate-only", "--postgres-address", "127.0.0.1:1"])
        .env("DATABASE_URL", "postgres://u@127.0.0.1:1/db")
        .env_remove("A2A_DATABASE_URL")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--postgres-user is required"));
}
#[test]
fn missing_environment_and_probe_database_conflicts_fail() {
    let output = Command::new(env!("CARGO_BIN_EXE_codetether-api"))
        .arg("--migrate-only")
        .env_remove("DATABASE_URL")
        .env_remove("A2A_DATABASE_URL")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("DATABASE_URL or A2A_DATABASE_URL"));
    let output = Command::new(env!("CARGO_BIN_EXE_codetether-api"))
        .args(["--probe-only", "--postgres-user", "u"])
        .env_remove("DATABASE_URL")
        .env_remove("A2A_DATABASE_URL")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--probe-only cannot be combined"));
}

#[test]
fn application_configuration_is_required_before_database_mutation() {
    let output = Command::new(env!("CARGO_BIN_EXE_codetether-api"))
        .args([
            "--postgres-address",
            "127.0.0.1:1",
            "--postgres-user",
            "u",
            "--postgres-database",
            "d",
        ])
        .env_remove("KEYCLOAK_ISSUER")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("KEYCLOAK_ISSUER is required"));
    assert!(!error.contains("migration connection failed"));
}
