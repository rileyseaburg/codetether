use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    process::{Child, Command, Stdio},
    time::Duration,
};
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn executable_serves_real_http_on_an_ephemeral_loopback_port() {
    let mut child = Process(
        Command::new(env!("CARGO_BIN_EXE_codetether-api"))
            .args(["--probe-only", "--listen", "127.0.0.1:0"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stderr = BufReader::new(child.0.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let address = line
        .strip_prefix("Rust API listening on http://")
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    client
        .write_all(b"GET /health/live HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "));
    assert!(response.contains("\"alive\""));
}

#[test]
fn executable_refuses_public_bind_and_does_not_print_unknown_arguments() {
    for args in [
        vec!["--listen", "0.0.0.0:8003"],
        vec!["--listen", "[::]:8003"],
        vec!["private-sentinel"],
        vec![],
        vec!["--probe-only", "--migrate-only"],
        vec!["--probe-only", "--postgres-user", "private-sentinel"],
        vec![
            "--postgres-user",
            "private-sentinel",
            "--postgres-user",
            "duplicate",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_codetether-api"))
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-sentinel"));
    }
}
