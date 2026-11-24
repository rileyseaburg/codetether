use codetether_api::forgejo::status_target::Client;
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
pub(super) fn start(number: u64) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "owner/repo", "test-token").unwrap();
    let handle = thread::spawn(move || {
        let row = format!(
            r#"{{"number":{number},"state":"open","merged":false,"mergeable":true,"head":{{"sha":"0123456789012345678901234567890123456789","ref":"fix/ci"}}}}"#
        );
        for (path, body) in [
            (
                "/api/v1/repos/owner/repo/pulls?state=open&limit=50&page=1".into(),
                format!("[{row}]"),
            ),
            (format!("/api/v1/repos/owner/repo/pulls/{number}"), row),
        ] {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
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
            let mut bytes = Vec::new();
            while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut buf = [0; 1024];
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            let request = String::from_utf8(bytes).unwrap();
            assert!(request.starts_with(&format!("GET {path} HTTP/1.1")));
            assert!(
                request
                    .to_lowercase()
                    .contains("authorization: token test-token")
            );
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, handle)
}
