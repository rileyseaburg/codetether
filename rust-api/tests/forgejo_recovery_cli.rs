use codetether_api::{
    http,
    json::{self, Value},
};
use std::{
    fs,
    io::{BufReader, Write},
    net::TcpListener,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[test]
fn dry_run_is_default_and_enqueue_is_explicit() {
    let dir = std::env::temp_dir().join(format!("ct-recovery-cli-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let token = dir.join("token");
    fs::write(&token, "test-secret\n").unwrap();
    for enqueue in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_codetether-forgejo-recover"));
        command
            .args([
                "owner/repo#7:issues:body",
                "--address",
                &address.to_string(),
                "--token-file",
            ])
            .arg(&token);
        if enqueue {
            command.arg("--enqueue");
        }
        let child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let socket = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        };
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        let request = http::read_request(&mut reader).unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.target, "/v1/agent/forgejo/legacy-recovery");
        assert!(
            request
                .headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("authorization")
                    && h.value == b"Bearer test-secret")
        );
        let Value::Object(body) = json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(body["enqueue"], Value::Bool(enqueue));
        assert_eq!(
            body["delivery_key"],
            Value::String("owner/repo#7:issues:body".into())
        );
        let response = format!(
            r#"{{"eligible":true,"queued":{enqueue},"reason":"eligible","delivery_key":"owner/repo#7:issues:body"}}"#
        );
        write!(
            reader.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("test-secret"));
    }
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn invalid_options_and_remote_endpoints_fail_before_reading_credentials() {
    for extra in [
        vec!["--enqueue", "--enqueue"],
        vec!["--address", "192.0.2.1:8003"],
        vec!["--address", "127.0.0.1:0"],
        vec!["--unknown"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_codetether-forgejo-recover"))
            .arg("owner/repo#7:issues:body")
            .args(extra)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("cannot open token"));
    }
}
