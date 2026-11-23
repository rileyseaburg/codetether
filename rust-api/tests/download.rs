use codetether_api::{http::download::Download, ids::Uuid};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

fn staged(bytes: &[u8]) -> File {
    let path = std::env::temp_dir().join(format!(
        "download-test-{}",
        Uuid::generate().unwrap().simple()
    ));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    fs::remove_file(path).unwrap();
    file.write_all(bytes).unwrap();
    file
}
fn download(file: File) -> Download {
    Download::new(file, vec![], Duration::from_secs(10), || true).unwrap()
}
#[test]
fn bounded_delivery_and_head_use_snapshot_length() {
    let bytes = vec![b'x'; 150_000];
    for head in [false, true] {
        let mut chunks = Vec::new();
        download(staged(&bytes))
            .drive(head, &AtomicBool::new(false), |part| {
                chunks.push(part.to_vec());
                Ok(())
            })
            .unwrap();
        assert!(String::from_utf8_lossy(&chunks[0]).contains("Content-Length: 150000\r\n"));
        assert!(chunks.iter().skip(1).all(|part| part.len() <= 65536));
        assert_eq!(
            chunks[1..].concat(),
            if head { vec![] } else { bytes.clone() }
        );
    }
}
#[test]
fn revoked_authority_stops_before_headers_or_next_chunk() {
    let allowed = Arc::new(AtomicBool::new(false));
    for initially_allowed in [false, true] {
        allowed.store(initially_allowed, Ordering::Release);
        let check = allowed.clone();
        let stream = Download::new(
            staged(&vec![b'x'; 150_000]),
            vec![],
            Duration::from_secs(10),
            move || check.load(Ordering::Acquire),
        )
        .unwrap();
        let mut writes = 0;
        let err = stream
            .drive(false, &AtomicBool::new(false), |_| {
                writes += 1;
                if writes == 2 {
                    allowed.store(false, Ordering::Release);
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(writes, if initially_allowed { 2 } else { 0 });
    }
}
#[test]
fn truncated_files_fail_and_appended_bytes_are_not_sent() {
    let file = staged(b"abc");
    let copy = file.try_clone().unwrap();
    let stream = download(file);
    copy.set_len(1).unwrap();
    assert_eq!(
        stream
            .drive(false, &AtomicBool::new(false), |_| Ok(()))
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
    let file = staged(b"abc");
    let mut copy = file.try_clone().unwrap();
    let stream = download(file);
    use std::io::{Seek, SeekFrom};
    copy.seek(SeekFrom::End(0)).unwrap();
    copy.write_all(b"extra").unwrap();
    copy.seek(SeekFrom::Start(0)).unwrap();
    let mut chunks = Vec::new();
    stream
        .drive(false, &AtomicBool::new(false), |part| {
            chunks.push(part.to_vec());
            Ok(())
        })
        .unwrap();
    assert_eq!(chunks[1..].concat(), b"abc");
}
#[test]
fn invalid_headers_lifetimes_and_shutdown_cannot_deliver() {
    for headers in [
        vec![("Content-Length".into(), "99".into())],
        vec![("X-Test".into(), "bad\r\nvalue".into())],
    ] {
        assert!(
            Download::new(staged(b"secret"), headers, Duration::from_secs(1), || true).is_err()
        );
    }
    for lifetime in [Duration::ZERO, Duration::from_secs(901)] {
        assert!(Download::new(staged(b"secret"), vec![], lifetime, || true).is_err());
    }
    let err = download(staged(b"secret"))
        .drive(false, &AtomicBool::new(true), |_| {
            panic!("shutdown must withhold headers")
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn server_delivers_file_with_exact_http_length() {
    use codetether_api::http::{self, Outgoing, ServerConfig};
    use std::{
        io::Read,
        net::{TcpListener, TcpStream},
        sync::Mutex,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let pending = Mutex::new(Some(download(staged(b"test payload"))));
    let server = std::thread::spawn(move || {
        http::serve(listener, ServerConfig::default(), shutdown, move |_| {
            Outgoing::Download(pending.lock().unwrap().take().unwrap())
        })
        .unwrap()
    });
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
        .write_all(b"GET /download HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    let result = socket.read_to_string(&mut response);
    stop.store(true, Ordering::Release);
    server.join().unwrap();
    result.unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.contains("Content-Length: 12"));
    assert_eq!(body, "test payload");
}
