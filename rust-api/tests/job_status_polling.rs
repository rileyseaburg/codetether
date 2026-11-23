#![cfg(target_os = "linux")]
use codetether_api::job_supervisor::{
    TaskStatus,
    config::Config,
    polling::{LocalStatusSource, Observation, PollError, Poller, StatusSource, decode_status},
};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

fn config(server: &str) -> Config {
    Config::from_env(&BTreeMap::from([
        ("JOB_TASK_ID".into(), "task:1".into()),
        ("JOB_WORKER_NAME".into(), "worker".into()),
        ("CODETETHER_SERVER".into(), server.into()),
        ("CODETETHER_TOKEN".into(), "test-token".into()),
    ]))
    .unwrap()
}

#[test]
fn validates_identity_status_utf8_and_budgets() {
    assert_eq!(
        decode_status(
            br#"{"id":"task:1","status":"completed","output":"private"}"#,
            "task:1"
        ),
        Ok(TaskStatus::Completed)
    );
    for body in [
        br#"{"id":"other","status":"completed"}"#.as_slice(),
        b"[]",
        br#"{"status":"completed"}"#,
    ] {
        assert_eq!(
            decode_status(body, "task:1"),
            Err(PollError::IdentityInvalid)
        );
    }
    for body in [
        br#"{"id":"task:1","status":"success"}"#.as_slice(),
        br#"{"id":"task:1","status":null}"#,
    ] {
        assert_eq!(decode_status(body, "task:1"), Err(PollError::StatusInvalid));
    }
    for body in [
        br#"{"id":"task:1","status":"failed","status":"completed"}"#.as_slice(),
        &[0xff],
        b"not json",
    ] {
        assert_eq!(
            decode_status(body, "task:1"),
            Err(PollError::ResponseInvalid)
        );
    }
    assert_eq!(
        decode_status(&vec![b' '; 1024 * 1024 + 1], "task:1"),
        Err(PollError::ResponseTooLarge)
    );
}

fn request(stream: &TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        headers.push_str(&line);
        if line == "\r\n" {
            return headers;
        }
    }
}

#[test]
fn uses_encoded_task_path_bearer_and_never_follows_redirects() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let redirect = TcpListener::bind("127.0.0.1:0").unwrap();
    redirect.set_nonblocking(true).unwrap();
    let destination = redirect.local_addr().unwrap();
    let server = format!("http://{}/prefix", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        for status in [200, 302] {
            let (mut stream, _) = listener.accept().unwrap();
            let headers = request(&stream);
            assert!(headers.starts_with("GET /prefix/v1/agent/tasks/task%3A1 HTTP/1.1\r\n"));
            assert!(headers.contains("Authorization: Bearer test-token\r\n"));
            let body = r#"{"id":"task:1","status":"running"}"#;
            write!(stream, "HTTP/1.1 {status} Status\r\nLocation: http://{destination}/steal\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let mut source = LocalStatusSource::new(config(&server)).unwrap();
    assert_eq!(source.read(Duration::from_secs(2)), Ok(TaskStatus::Running));
    assert_eq!(
        source.read(Duration::from_secs(2)),
        Err(PollError::Http(302))
    );
    thread.join().unwrap();
    assert!(matches!(redirect.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    for server in ["https://127.0.0.1", "http://example.invalid"] {
        assert_eq!(
            LocalStatusSource::new(config(server)).err(),
            Some("job_transport_unavailable")
        );
    }
}

struct Slow {
    calls: Arc<AtomicUsize>,
    started: mpsc::SyncSender<Duration>,
    release: mpsc::Receiver<()>,
    finished: mpsc::SyncSender<()>,
}
impl StatusSource for Slow {
    fn read(&mut self, timeout: Duration) -> Observation {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.started.send(timeout).unwrap();
        self.release.recv().unwrap();
        self.finished.send(()).unwrap();
        Ok(TaskStatus::Completed)
    }
}

#[test]
fn slow_source_never_blocks_supervisor_shutdown_or_runs_overlapping_requests() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (start_tx, start_rx) = mpsc::sync_channel(1);
    let (release, release_rx) = mpsc::sync_channel(1);
    let (finish_tx, finished) = mpsc::sync_channel(1);
    let source = Slow {
        calls: calls.clone(),
        started: start_tx,
        release: release_rx,
        finished: finish_tx,
    };
    let poller = Poller::start(source, Instant::now() + Duration::from_secs(1)).unwrap();
    let timeout = start_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(timeout <= Duration::from_secs(1));
    assert_eq!(poller.next(Duration::from_millis(10)), None);
    let start = Instant::now();
    drop(poller);
    assert!(start.elapsed() < Duration::from_millis(100));
    release.send(()).unwrap();
    finished.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn discards_completion_returned_after_job_deadline() {
    let (start_tx, start_rx) = mpsc::sync_channel(1);
    let (release, release_rx) = mpsc::sync_channel(1);
    let (finish_tx, finished) = mpsc::sync_channel(1);
    let source = Slow {
        calls: Arc::new(AtomicUsize::new(0)),
        started: start_tx,
        release: release_rx,
        finished: finish_tx,
    };
    let deadline = Instant::now() + Duration::from_millis(100);
    let poller = Poller::start(source, deadline).unwrap();
    start_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    std::thread::sleep(
        deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(5),
    );
    release.send(()).unwrap();
    finished.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(poller.next(Duration::from_secs(1)), None);
}

#[test]
fn reloads_svid_for_each_http_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let path = std::env::temp_dir().join(format!("ct-poll-token-{}", std::process::id()));
    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _remove = Remove(path.clone());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    file.write_all(b"first.jwt.token\n").unwrap();
    drop(file);
    let config = Config::from_env(&BTreeMap::from([
        ("JOB_TASK_ID".into(), "task:1".into()),
        ("JOB_WORKER_NAME".into(), "worker".into()),
        (
            "CODETETHER_SERVER".into(),
            format!("http://{}", listener.local_addr().unwrap()),
        ),
        ("CODETETHER_SVID_PATH".into(), path.to_str().unwrap().into()),
    ]))
    .unwrap();
    let server = std::thread::spawn(move || {
        for expected in ["first.jwt.token", "second.jwt.token"] {
            let (mut stream, _) = listener.accept().unwrap();
            assert!(request(&stream).contains(&format!("Authorization: Bearer {expected}\r\n")));
            let body = r#"{"id":"task:1","status":"running"}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut source = LocalStatusSource::new(config).unwrap();
    assert_eq!(source.read(Duration::from_secs(2)), Ok(TaskStatus::Running));
    std::fs::write(&path, "second.jwt.token").unwrap();
    assert_eq!(source.read(Duration::from_secs(2)), Ok(TaskStatus::Running));
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        source.read(Duration::from_secs(2)),
        Err(PollError::Credential)
    );
    server.join().unwrap();
}

#[test]
fn resolves_configured_http_names_and_uses_explicit_https_gateway() {
    for secure in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let authority = if secure {
            "api.example.invalid".to_owned()
        } else {
            format!("localhost:{}", address.port())
        };
        let url = format!(
            "{}://{authority}/prefix",
            if secure { "https" } else { "http" }
        );
        let mut settings = config(&url);
        if secure {
            settings.poll_gateway = Some(address);
        }
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let headers = request(&stream);
            assert!(headers.contains(&format!("Host: {authority}\r\n")));
            assert!(headers.starts_with("GET /prefix/v1/agent/tasks/task%3A1 HTTP/1.1\r\n"));
            let body = r#"{"id":"task:1","status":"completed"}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut source = LocalStatusSource::new(settings).unwrap();
        assert_eq!(
            source.read(Duration::from_secs(2)),
            Ok(TaskStatus::Completed)
        );
        server.join().unwrap();
    }
}

#[test]
fn gateway_must_be_an_explicit_loopback_socket() {
    for gateway in [
        "192.0.2.1:443",
        "127.0.0.1:0",
        "localhost:443",
        "https://127.0.0.1:443",
    ] {
        let env = BTreeMap::from([
            ("JOB_TASK_ID".into(), "task".into()),
            ("JOB_WORKER_NAME".into(), "worker".into()),
            (
                "CODETETHER_SERVER".into(),
                "https://api.example.invalid".into(),
            ),
            ("CODETETHER_TOKEN".into(), "token".into()),
            ("JOB_API_GATEWAY".into(), gateway.into()),
        ]);
        assert!(Config::from_env(&env).is_err());
    }
    let mut settings = config("https://api.example.invalid");
    settings.poll_gateway = Some("192.0.2.1:443".parse().unwrap());
    assert!(LocalStatusSource::new(settings).is_err());
}
