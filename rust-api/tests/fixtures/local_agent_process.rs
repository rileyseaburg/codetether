//! Disposable executable for native process-lifecycle integration tests.
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    time::Duration,
};
fn main() {
    if let Some(path) = std::env::var_os("EXIT_FILE") {
        std::thread::spawn(move || {
            while !std::path::Path::new(&path).exists() {
                std::thread::sleep(Duration::from_millis(10));
            }
            std::process::exit(0);
        });
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(args.len(), 5);
    assert_eq!(&args[..4], ["serve", "--hostname", "127.0.0.1", "--port"]);
    assert_eq!(
        std::env::var("CODETETHER_AUTH_TOKEN").unwrap(),
        "synthetic-process-token"
    );
    assert_eq!(std::env::var("NO_COLOR").unwrap(), "1");
    assert!(std::env::var("PATH").is_err());
    assert_eq!(
        std::env::current_dir().unwrap(),
        std::path::PathBuf::from(std::env::var("EXPECTED_DIRECTORY").unwrap())
    );
    match std::env::var("FIXTURE_MODE").unwrap().as_str() {
        "exit" => std::process::exit(13),
        "timeout" => loop {
            std::thread::sleep(Duration::from_secs(60));
        },
        "serve" => (),
        _ => panic!("invalid fixture mode"),
    }
    let listener = TcpListener::bind(format!("127.0.0.1:{}", args[4])).unwrap();
    for socket in listener.incoming() {
        let mut socket = socket.unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let mut length = 0usize;
        let mut authorized = false;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
            if name.eq_ignore_ascii_case("authorization") {
                authorized = value.trim() == "Bearer synthetic-process-token";
            }
        }
        assert!(length < 1048576);
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let parts: Vec<_> = first.split_whitespace().collect();
        let (status, response) = match (parts[0], parts[1]) {
            ("GET", "/health") => (200, "ok".into()),
            ("GET", "/api/session/s1") => {
                assert!(authorized);
                let directory = std::env::var("EXPECTED_DIRECTORY").unwrap();
                (
                    200,
                    format!(
                        r#"{{"id":"s1","agent":"build","metadata":{{"directory":{directory:?},"model":null}},"messages":[]}}"#
                    ),
                )
            }
            ("POST", "/api/session/s1/prompt") => {
                assert!(authorized);
                let body = String::from_utf8(body).unwrap();
                assert!(body.starts_with("{\"message\":"));
                assert!(!body.contains("\"content\":"));
                if body.contains("Block until interrupted") {
                    let directory = std::env::var("EXPECTED_DIRECTORY").unwrap();
                    std::fs::write(
                        std::path::Path::new(&directory).join("prompt-blocked"),
                        "ready",
                    )
                    .unwrap();
                    loop {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }

                (
                    200,
                    r#"{"session_id":"s1","text":"done","budget_exhausted":false}"#.into(),
                )
            }
            _ => (404, "unsupported route".into()),
        };
        write!(
            socket,
            "HTTP/1.1 {status} Result\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        )
        .unwrap();
    }
}
