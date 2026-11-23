use codetether_api::{
    app,
    http::{self, Request, Response, ServerConfig},
};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

struct Running {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<std::io::Result<()>>>,
}
impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
fn start<F: Fn(Request) -> Response + Send + Sync + 'static>(
    handler: F,
    config: ServerConfig,
) -> Running {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let thread = thread::spawn(move || http::serve(listener, config, shutdown, handler));
    Running {
        address,
        stop,
        thread: Some(thread),
    }
}
fn connect(server: &Running) -> TcpStream {
    let stream = TcpStream::connect(server.address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
}
fn receive(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    match stream.read_to_end(&mut bytes) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset && !bytes.is_empty() => {}
        Err(e) => panic!("response read: {e}"),
    }
    String::from_utf8(bytes).unwrap()
}
fn exchange(server: &Running, request: &str) -> String {
    let mut stream = connect(server);
    stream.write_all(request.as_bytes()).unwrap();
    receive(&mut stream)
}

#[test]
fn real_requests_distinguish_liveness_from_readiness() {
    let server = start(app::handle, ServerConfig::default());
    let live = exchange(
        &server,
        "GET /health/live HTTP/1.1\r\nHost: localhost\r\n\r\n",
    );
    assert!(live.starts_with("HTTP/1.1 200 "));
    assert!(live.contains("\"alive\""));
    let ready = exchange(&server, "GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(ready.starts_with("HTTP/1.1 503 "));
    assert!(ready.contains("\"not_ready\""));
    let rpc = exchange(
        &server,
        "POST /v1/a2a HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer unverified\r\nContent-Length: 2\r\n\r\n{}",
    );
    assert!(rpc.starts_with("HTTP/1.1 503 "));
    assert!(rpc.contains("migration_incomplete"));
    let head = exchange(
        &server,
        "HEAD /health/live HTTP/1.1\r\nHost: localhost\r\n\r\n",
    );
    assert!(head.starts_with("HTTP/1.1 200 "));
    assert!(head.ends_with("\r\n\r\n"));
}

#[test]
fn real_chunked_request_reaches_handler_once() {
    let count = Arc::new(AtomicUsize::new(0));
    let handled = count.clone();
    let server = start(
        move |request| {
            handled.fetch_add(1, Ordering::Relaxed);
            Response {
                status: 200,
                headers: vec![],
                body: request.body,
            }
        },
        ServerConfig::default(),
    );
    let output = exchange(
        &server,
        "POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\nGET / HTTP/1.1\r\nHost: localhost\r\n\r\n",
    );
    assert!(output.ends_with("\r\n\r\nhi"));
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[test]
fn trickled_input_cannot_extend_total_read_deadline() {
    let config = ServerConfig {
        timeout: Duration::from_millis(150),
        ..ServerConfig::default()
    };
    let server = start(app::handle, config);
    let mut stream = connect(&server);
    let mut sender = stream.try_clone().unwrap();
    let started = Instant::now();
    let writer = thread::spawn(move || {
        for _ in 0..30 {
            if sender.write_all(b"G").is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
    });
    let response = receive(&mut stream);
    let elapsed = started.elapsed();
    writer.join().unwrap();
    assert!(response.starts_with("HTTP/1.1 408 "));
    assert!(
        elapsed < Duration::from_secs(1),
        "deadline extended: {elapsed:?}"
    );
}

#[test]
fn saturated_pool_returns_503_without_spawning_more_workers() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release = Mutex::new(release_rx);
    let server = start(
        move |_| {
            entered_tx.send(()).unwrap();
            release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Response {
                status: 200,
                headers: vec![],
                body: vec![],
            }
        },
        ServerConfig {
            workers: 1,
            pending: 0,
            ..ServerConfig::default()
        },
    );
    // Wait until the worker is receiving; a rendezvous queue can reject the
    // first request during startup, so retry only those explicit 503 responses.
    let mut accepted = None;
    for _ in 0..20 {
        let mut first = connect(&server);
        first
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        if entered_rx.recv_timeout(Duration::from_millis(50)).is_ok() {
            accepted = Some(first);
            break;
        }
        assert!(receive(&mut first).starts_with("HTTP/1.1 503 "));
    }
    let first = accepted.expect("worker did not accept a request");
    let rejected = exchange(&server, "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    release_tx.send(()).unwrap();
    let mut first = first;
    let accepted = receive(&mut first);
    assert!(rejected.starts_with("HTTP/1.1 503 "));
    assert!(accepted.starts_with("HTTP/1.1 200 "));
}

#[test]
fn retired_opencode_routes_report_gone_without_echoing_queries() {
    let server = start(app::handle, ServerConfig::default());
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] {
        for path in ["/v1/opencode", "/v1/opencode/workers/register"] {
            let response = exchange(&server, &format!("{method} {path}?token=must-not-echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
            assert!(response.starts_with("HTTP/1.1 410 Gone\r\n"), "{response}");
            assert!(response.contains("Deprecation: @1778025600\r\n"));
            assert!(response.contains("Sunset: Wed, 06 May 2026 00:00:00 GMT\r\n"));
            assert!(response.contains("Link: </v1/agent>; rel=\"successor-version\"\r\n"));
            assert!(!response.contains("must-not-echo"));
            let body=response.split_once("\r\n\r\n").unwrap().1;
            if method=="HEAD" { assert!(body.is_empty()); }
            else {
                assert!(body.contains("deprecated_api_gone"));
                assert!(body.contains(path));
                assert!(body.contains("replacement_base"));
            }
        }
    }
    let adjacent=exchange(&server,"GET /v1/opencode-other HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    assert!(adjacent.starts_with("HTTP/1.1 404"));
}
