use codetether_api::http::{
    Error,
    client::{LocalClient, read_response},
};
use std::{
    io::{Cursor, Write},
    net::TcpListener,
    time::Duration,
};
#[test]
fn accepts_framed_chunked_and_close_delimited_responses() {
    for bytes in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n"[..],
        &b"HTTP/1.0 200 OK\r\n\r\n{}"[..],
    ] {
        let response = read_response(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"{}");
    }
}
#[test]
fn rejects_ambiguous_truncated_compressed_and_oversized_responses() {
    for bytes in [
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: 9999999999\r\n\r\n",
        "HTTP/1.1 101 Switching Protocols\r\n\r\n",
    ] {
        assert!(read_response(&mut Cursor::new(bytes)).is_err());
    }
}
#[test]
fn client_enforces_local_address_and_total_read_deadline() {
    assert!(LocalClient::new("192.0.2.1:8181".parse().unwrap(), Duration::from_secs(1)).is_err());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client =
        LocalClient::new(listener.local_addr().unwrap(), Duration::from_millis(40)).unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        for byte in b"HTTP/1.1 200 OK\r\n" {
            if socket.write_all(&[*byte]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    });
    assert!(matches!(
        client.post_json("/query", b"{}"),
        Err(Error::Timeout)
    ));
    server.join().unwrap();
}
