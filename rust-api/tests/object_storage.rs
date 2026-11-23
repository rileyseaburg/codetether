//! Optional real S3 wire-contract test. Runtime code has no dependency on these tools.
use codetether_api::{
    http::client::object_head::Gateway,
    object_storage::{Method, Signer},
};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
struct Server {
    child: Child,
    directory: PathBuf,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.directory);
    }
}
fn curl(cert: &Path, args: &[&str]) -> std::process::Output {
    let output = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--http1.1",
            "--noproxy",
            "*",
            "--max-time",
            "10",
            "--cacert",
        ])
        .arg(cert)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "curl failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}
fn status(cert: &Path, args: &[&str]) -> String {
    let mut flags = vec!["--output", "/dev/null", "--write-out", "%{http_code}"];
    flags.extend_from_slice(args);
    String::from_utf8(curl(cert, &flags).stdout).unwrap()
}
#[test]
#[ignore = "requires CODETETHER_TEST_MINIO_BINARY, openssl, and curl with aws-sigv4"]
fn real_s3_accepts_bound_upload_and_rejects_modified_requests() {
    let binary =
        std::env::var_os("CODETETHER_TEST_MINIO_BINARY").expect("set CODETETHER_TEST_MINIO_BINARY");
    let directory = std::env::temp_dir().join(format!(
        "codetether-s3-test-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&directory).unwrap();
    let certs = directory.join("certs");
    fs::create_dir(&certs).unwrap();
    let cert = certs.join("public.crt");
    let key = certs.join("private.key");
    let output = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=127.0.0.1",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-keyout",
        ])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .unwrap();
    assert!(output.status.success());
    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let data = directory.join("data");
    fs::create_dir(&data).unwrap();
    let log_path = directory.join("minio.log");
    let log = fs::File::create(&log_path).unwrap();
    let child = Command::new(binary)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("MC_CONFIG_DIR", directory.join("mc"))
        .env("MINIO_ROOT_USER", "fixture-access")
        .env("MINIO_ROOT_PASSWORD", "fixture-secret-password")
        .env("MINIO_BROWSER", "off")
        .args(["server", "--address", &address.to_string(), "--certs-dir"])
        .arg(&certs)
        .arg(&data)
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .spawn()
        .unwrap();
    let mut server = Server { child, directory };
    let origin = format!("https://{address}");
    let health = format!("{origin}/minio/health/live");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(
            server.child.try_wait().unwrap().is_none(),
            "MinIO exited: {}",
            fs::read_to_string(&log_path).unwrap_or_default()
        );
        let ready = Command::new("curl")
            .args(["--silent", "--noproxy", "*", "--max-time", "1", "--cacert"])
            .arg(&cert)
            .args([
                "--output",
                "/dev/null",
                "--write-out",
                "%{http_code}",
                &health,
            ])
            .output()
            .unwrap();
        if ready.status.success() && ready.stdout == b"200" {
            break;
        }
        assert!(Instant::now() < deadline, "MinIO readiness timeout");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        status(
            &cert,
            &[
                "--aws-sigv4",
                "aws:amz:us-east-1:s3",
                "--user",
                "fixture-access:fixture-secret-password",
                "--request",
                "PUT",
                &format!("{origin}/workspace-bucket")
            ]
        ),
        "200"
    );
    let now = Command::new("date")
        .args(["-u", "+%Y%m%dT%H%M%SZ"])
        .output()
        .unwrap();
    assert!(now.status.success());
    let stamp = String::from_utf8(now.stdout).unwrap();
    let stamp = stamp.trim();
    let signer = Signer::new(
        &origin,
        "us-east-1",
        "fixture-access",
        "fixture-secret-password",
        None,
    )
    .unwrap();
    let object = "workspaces/fixture.tar.gz";
    // Content is opaque to the API; this test verifies transport, not archive validity.
    let body = "fixture archive bytes";
    let upload = signer
        .presign_upload("workspace-bucket", object, stamp, 300, body.len() as u64)
        .unwrap();
    assert_eq!(
        status(
            &cert,
            &[
                "--request",
                "PUT",
                "--header",
                "Content-Type: application/gzip",
                "--data-binary",
                body,
                upload.as_str()
            ]
        ),
        "200"
    );
    for (value, media) in [("wrong length", "application/gzip"), (body, "text/plain")] {
        assert_eq!(
            status(
                &cert,
                &[
                    "--request",
                    "PUT",
                    "--header",
                    &format!("Content-Type: {media}"),
                    "--data-binary",
                    value,
                    upload.as_str()
                ]
            ),
            "403"
        );
    }
    let tampered = upload.as_str().replace("fixture.tar.gz", "foreign.tar.gz");
    assert_eq!(
        status(
            &cert,
            &[
                "--request",
                "PUT",
                "--header",
                "Content-Type: application/gzip",
                "--data-binary",
                body,
                &tampered
            ]
        ),
        "403"
    );
    let download = signer
        .presign(Method::Get, Some("workspace-bucket"), object, stamp, 300)
        .unwrap();
    assert_eq!(
        curl(&cert, &["--fail", download.as_str()]).stdout,
        body.as_bytes()
    );
    let head = signer
        .presign(Method::Head, Some("workspace-bucket"), object, stamp, 300)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let gateway = Gateway::new(
        listener.local_addr().unwrap(),
        &origin,
        "fixture-proxy-token",
    )
    .unwrap();
    let expected = head.as_str().to_owned();
    // Test-only TLS gateway forwards exactly this signed URL using verified TLS.
    let worker = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) => panic!("gateway accept: {e}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, format!("HEAD {expected} HTTP/1.1\r\n"));
        let mut authenticated = false;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if line == "Proxy-Authorization: Bearer fixture-proxy-token\r\n" {
                authenticated = true;
            }
        }
        assert!(authenticated);
        let headers = curl(
            &cert,
            &[
                "--head",
                "--output",
                "/dev/null",
                "--dump-header",
                "-",
                &expected,
            ],
        )
        .stdout;
        stream.write_all(&headers).unwrap();
    });
    let metadata = gateway.head(&head).unwrap();
    worker.join().unwrap();
    assert_eq!(metadata.status, 200);
    assert_eq!(metadata.content_length, Some(body.len() as u64));
    assert!(metadata.etag.is_some());
}
