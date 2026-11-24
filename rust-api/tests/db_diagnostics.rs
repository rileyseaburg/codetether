use std::process::Command;
#[test]
fn diagnostic_help_needs_no_database_and_failures_do_not_echo_credentials() {
    let binary = env!("CARGO_BIN_EXE_codetether-db-diagnostics");
    let help = Command::new(binary)
        .env_clear()
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--worker-registry-size"));
    assert!(String::from_utf8_lossy(&help.stdout).contains("--rls-status"));
    for args in [
        vec!["--worker-registry-size"],
        vec!["--rls-status"],
        vec!["unknown-secret-argument"],
        vec!["--worker-query-check", "tenant"],
    ] {
        let result = Command::new(binary)
            .env_clear()
            .env(
                "DATABASE_URL",
                "postgresql://user:never-print-this@remote.example/db",
            )
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!error.contains("never-print-this"));
        assert!(!error.contains("unknown-secret-argument"));
        assert!(!error.contains("remote.example"));
    }
}
