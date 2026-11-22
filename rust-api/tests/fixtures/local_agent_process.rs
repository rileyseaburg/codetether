//! Disposable executable for native process-lifecycle integration tests.
use std::{
    io::{BufRead, BufReader, Write},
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
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .unwrap();
    }
}
