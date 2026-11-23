use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[test]
fn probes_check_the_existing_server_without_initializing_database_or_identity() {
    let binary = env!("CARGO_BIN_EXE_codetether-api");
    let mut server = Server(
        Command::new(binary)
            .env_clear()
            .args(["--probe-only", "--listen", "127.0.0.1:0"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut logs = BufReader::new(server.0.stderr.take().unwrap());
    let mut line = String::new();
    logs.read_line(&mut line).unwrap();
    let address = line
        .strip_prefix("Rust API listening on http://")
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let probe = |kind: &str| {
        Command::new(binary)
            .env_clear()
            .args([kind, "--listen", address])
            .output()
            .unwrap()
    };
    assert!(probe("--check-live").status.success());
    assert!(!probe("--check-ready").status.success());
    for extra in ["--probe-only", "--migrate-only", "--check-ready"] {
        assert!(
            !Command::new(binary)
                .env_clear()
                .args(["--check-live", "--listen", address, extra])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    assert!(!probe("--check-live").status.success());
}
