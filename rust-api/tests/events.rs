use codetether_api::{
    http::{
        self, Outgoing, Response, ServerConfig,
        events::{Event, EventError, EventStream},
    },
    json::Value,
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
fn server(
    stream: EventStream,
) -> (
    std::net::SocketAddr,
    Arc<AtomicBool>,
    std::thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let pending = Mutex::new(Some(stream));
    let thread = std::thread::spawn(move || {
        http::serve(
            listener,
            ServerConfig::default(),
            shutdown,
            move |_| match pending.lock().unwrap().take() {
                Some(stream) => Outgoing::Events(stream),
                None => Response::json(404, &Value::Null).into(),
            },
        )
        .unwrap()
    });
    (address, stop, thread)
}
fn connect(address: std::net::SocketAddr, method: &str) -> BufReader<TcpStream> {
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        socket,
        "{method} /events HTTP/1.1\r\nHost: localhost\r\n\r\n"
    )
    .unwrap();
    let mut reader = BufReader::new(socket);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line);
    }
    assert!(headers.starts_with("HTTP/1.1 200"));
    assert!(headers.contains("Content-Type: text/event-stream"));
    assert!(!headers.contains("Content-Length"));
    reader
}
struct Guard(Arc<AtomicBool>);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
#[test]
fn event_framing_prevents_field_injection_and_bounds_payloads() {
    assert_eq!(
        Event::json(
            Some("status"),
            Some("1"),
            &Value::String("line\nbreak".into())
        )
        .unwrap()
        .as_bytes(),
        b"event: status\nid: 1\ndata: \"line\\nbreak\"\n\n"
    );
    assert!(matches!(
        Event::json(Some("status\ndata: forged"), None, &Value::Null),
        Err(EventError::InvalidField)
    ));
    assert!(matches!(
        Event::json(None, None, &Value::String("a".repeat(65536))),
        Err(EventError::TooLarge)
    ));
}
#[test]
fn live_event_is_flushed_before_publisher_finishes_and_final_event_closes() {
    let (sender, stream) = EventStream::channel(2).unwrap();
    let dropped = Arc::new(AtomicBool::new(false));
    let (address, stop, thread) = server(stream.with_guard(Guard(dropped.clone())));
    let mut reader = connect(address, "GET");
    sender
        .send(Event::json(None, None, &Value::String("first".into())).unwrap())
        .unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, "data: \"first\"\n");
    sender
        .send(
            Event::json(None, None, &Value::String("last".into()))
                .unwrap()
                .close_stream(),
        )
        .unwrap();
    let mut rest = String::new();
    reader.read_to_string(&mut rest).unwrap();
    assert!(rest.ends_with("data: \"last\"\n\n"));
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
    assert!(dropped.load(Ordering::Acquire));
    assert!(matches!(
        sender.send(Event::json(None, None, &Value::Null).unwrap()),
        Err(EventError::Closed)
    ));
}
#[test]
fn overflow_disconnects_and_head_never_streams_a_body() {
    for head in [false, true] {
        let (sender, stream) = EventStream::channel(1).unwrap();
        sender
            .send(Event::json(None, None, &Value::Null).unwrap())
            .unwrap();
        if !head {
            assert!(matches!(
                sender.send(Event::json(None, None, &Value::Null).unwrap()),
                Err(EventError::Overflow)
            ));
        }
        let (address, stop, thread) = server(stream);
        let mut reader = connect(address, if head { "HEAD" } else { "GET" });
        let mut body = String::new();
        reader.read_to_string(&mut body).unwrap();
        assert!(body.is_empty());
        stop.store(true, Ordering::Release);
        thread.join().unwrap();
    }
}
#[test]
fn shutdown_interrupts_an_idle_subscriber() {
    let (_sender, stream) = EventStream::channel(1).unwrap();
    let (address, stop, thread) = server(stream);
    let _reader = connect(address, "GET");
    let start = Instant::now();
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn saturated_stream_pool_keeps_normal_requests_available() {
    use codetether_api::http::Request;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let senders = Arc::new(Mutex::new(Vec::new()));
    let publishers = senders.clone();
    let thread = std::thread::spawn(move || {
        http::serve(
            listener,
            ServerConfig {
                workers: 1,
                pending: 4,
                timeout: Duration::from_secs(1),
            },
            shutdown,
            move |request: Request| {
                if request.path() == "/health" {
                    return Outgoing::Buffered(Response::json(
                        200,
                        &Value::String("available".into()),
                    ));
                }
                let (sender, stream) = EventStream::channel(1).unwrap();
                publishers.lock().unwrap().push(sender);
                Outgoing::Events(stream)
            },
        )
        .unwrap()
    });
    let mut stream = connect(address, "GET");
    let exchange = |path: &str| {
        let mut socket = TcpStream::connect(address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(socket, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    };
    let health = exchange("/health");
    assert!(health.starts_with("HTTP/1.1 200"));
    assert!(health.contains("available"));
    let rejected = exchange("/another-stream");
    assert!(rejected.starts_with("HTTP/1.1 503"));
    // The rejected stream's receiver is dropped instead of occupying a queue.
    assert!(
        senders.lock().unwrap()[1]
            .send(Event::json(None, None, &Value::Null).unwrap())
            .is_err()
    );
    senders.lock().unwrap()[0]
        .send(
            Event::json(None, None, &Value::String("done".into()))
                .unwrap()
                .close_stream(),
        )
        .unwrap();
    let mut tail = String::new();
    stream.read_to_string(&mut tail).unwrap();
    assert!(tail.contains("done"));
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
}

#[test]
fn idle_credential_expiry_closes_socket_and_drops_subscription() {
    let (_sender, stream) = EventStream::channel(1).unwrap();
    let dropped = Arc::new(AtomicBool::new(false));
    let stream = stream
        .with_guard(Guard(dropped.clone()))
        .with_deadline(std::time::SystemTime::now() + Duration::from_millis(100))
        .unwrap();
    let (address, stop, thread) = server(stream);
    let mut reader = connect(address, "GET");
    let mut body = String::new();
    reader.read_to_string(&mut body).unwrap();
    assert!(body.is_empty());
    assert!(dropped.load(Ordering::Acquire));
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
}

#[test]
fn pull_source_delivers_large_frames_and_stops_at_terminal_event() {
    let (sender, stream) = EventStream::channel(1).unwrap();
    let next = Mutex::new(0);
    let value = Value::String("x".repeat(70000));
    assert!(Event::json(Some("output"), Some("1"), &value).is_err());
    assert!(Event::json_with_limit(None, None, &value, 3 * 1024 * 1024).is_err());
    let stream = stream.with_guard(sender).with_source(move || {
        let mut n = next.lock().unwrap();
        *n += 1;
        match *n {
            1 => Ok(Some(
                Event::json_with_limit(Some("output"), Some("1"), &value, 2 * 1024 * 1024).unwrap(),
            )),
            2 => Ok(Some(
                Event::json(Some("done"), None, &Value::Null)
                    .unwrap()
                    .close_stream(),
            )),
            _ => panic!("source polled after terminal frame"),
        }
    });
    let (address, stop, thread) = server(stream);
    let mut reader = connect(address, "GET");
    let mut body = String::new();
    reader.read_to_string(&mut body).unwrap();
    assert!(body.contains("id: 1\n"));
    assert!(body.contains(&"x".repeat(70000)));
    assert!(body.ends_with("data: null\n\n"));
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
}
#[test]
fn pull_source_error_closes_without_a_done_event() {
    let (sender, stream) = EventStream::channel(1).unwrap();
    let stream = stream
        .with_guard(sender)
        .with_source(|| Err(std::io::ErrorKind::PermissionDenied.into()));
    let (address, stop, thread) = server(stream);
    let mut reader = connect(address, "GET");
    let mut body = String::new();
    reader.read_to_string(&mut body).unwrap();
    assert!(body.is_empty());
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
}
