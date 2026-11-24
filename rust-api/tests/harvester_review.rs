use codetether_api::{harvester_review::Config, http};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    process::Command,
    time::Duration,
};

#[test]
fn opaque_reads_authenticate_afresh_and_reject_redirects_and_scope_changes() {
    let vault = TcpListener::bind("127.0.0.1:0").unwrap();
    let forgejo = TcpListener::bind("127.0.0.1:0").unwrap();
    let directory = std::env::temp_dir().join(format!("ct-review-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let jwt = directory.join("jwt");
    std::fs::write(&jwt, "fixture-jwt\n").unwrap();
    let config = Config {
        vault: vault.local_addr().unwrap(),
        forgejo: forgejo.local_addr().unwrap(),
        api_base: "https://forge.example/api/v1".into(),
        auth_mount: "kubernetes".into(),
        role: "harvester".into(),
        jwt_path: jwt,
        secret_path: "kv/data/codetether/harvester/forgejo-review".into(),
    };
    let provider = std::thread::spawn(move || {
        for i in 0..4 {
            let (mut stream, _) = vault.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(request.method, "POST");
            assert_eq!(request.target, "/v1/auth/kubernetes/login");
            assert!(
                std::str::from_utf8(&request.body)
                    .unwrap()
                    .contains("fixture-jwt")
            );
            let body = format!(r#"{{"auth":{{"client_token":"vault-{i}"}}}}"#);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let (mut stream, _) = vault.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(
                request.target,
                "/v1/kv/data/codetether/harvester/forgejo-review"
            );
            assert!(
                request
                    .headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case("x-vault-token")
                        && h.value == format!("vault-{i}").as_bytes())
            );
            let body = r#"{"data":{"data":{"api_base":"https://forge.example/api/v1","repo":"owner/repo","token":"forge-token"}}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let upstream = std::thread::spawn(move || {
        for (status, body) in [(200, "diff --git a/file b/file"), (302, "private-sentinel")] {
            let (mut stream, _) = forgejo.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(request.target, "/repos/owner/repo/pulls/1.diff");
            assert!(
                request
                    .headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case("authorization")
                        && h.value == b"token forge-token")
            );
            write!(stream, "HTTP/1.1 {status} Status\r\nLocation: https://elsewhere.invalid/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        forgejo.set_nonblocking(true).unwrap();
        forgejo
    });
    assert_eq!(
        config.read("/repos/owner/repo/pulls/1.diff").unwrap(),
        b"diff --git a/file b/file"
    );
    assert_eq!(
        config.read("/repos/owner/repo/pulls/1.diff"),
        Err("Forgejo request rejected")
    );
    assert_eq!(
        config.read("/repos/owner/elsewhere/pulls/1"),
        Err("path outside credential repository")
    );
    let other = Config {
        api_base: "https://other.example/api/v1".into(),
        ..config
    };
    assert_eq!(
        other.read("/repos/owner/repo/pulls/1"),
        Err("credential origin mismatch")
    );
    provider.join().unwrap();
    assert_eq!(
        upstream.join().unwrap().accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn cli_help_and_errors_need_no_credentials_and_never_echo_arguments() {
    let binary = env!("CARGO_BIN_EXE_codetether-forgejo-read");
    let help = Command::new(binary)
        .env_clear()
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    for args in [
        vec!["post", "private-sentinel"],
        vec!["--token", "private-sentinel"],
    ] {
        let output = Command::new(binary)
            .env_clear()
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-sentinel"));
    }
}
