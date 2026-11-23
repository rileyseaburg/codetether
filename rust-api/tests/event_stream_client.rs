use codetether_api::http::{
    self,
    client::{LocalClient, event_stream::Poll},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
fn server(response: Vec<u8>) -> (LocalClient, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
        .unwrap()
        .with_bearer("synthetic-token")
        .unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let request = http::read_request(&mut BufReader::new(&mut socket)).unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, "/event?directory=%2Fworkspace");
        assert_eq!(
            request.header_values("accept").collect::<Vec<_>>(),
            vec![b"text/event-stream".as_slice()]
        );
        assert_eq!(
            request.header_values("authorization").collect::<Vec<_>>(),
            vec![b"Bearer synthetic-token".as_slice()]
        );
        socket.write_all(&response).unwrap();
    });
    (client, server)
}
#[test]
fn reads_close_and_length_framing_without_waiting_for_a_buffered_response() {
    let body = b"data: first\n\ndata: second\n\n";
    for header in [String::new(), format!("Content-Length: {}\r\n", body.len())] {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n{header}\r\n"
        )
        .into_bytes();
        response.extend_from_slice(body);
        let (client, server) = server(response);
        let mut stream = client
            .open_events("/event?directory=%2Fworkspace", Duration::from_secs(2))
            .unwrap();
        let mut messages = vec![];
        loop {
            match stream.poll().unwrap() {
                Poll::Message(m) => messages.push(m.data),
                Poll::Pending => (),
                Poll::Closed => break,
            }
        }
        assert_eq!(messages, vec!["first", "second"]);
        server.join().unwrap();
    }
}
#[test]
fn chunked_state_survives_idle_between_header_and_body_bytes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        http::read_request(&mut BufReader::new(&mut socket)).unwrap();
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n9;test=yes\r").unwrap();
        thread::sleep(Duration::from_millis(220));
        socket
            .write_all(b"\ndata: x\n\n\r\n0\r\nX-Trace: okay\r\n\r\n")
            .unwrap();
    });
    let mut stream = client
        .open_events("/event", Duration::from_secs(2))
        .unwrap();
    assert!(matches!(stream.poll().unwrap(), Poll::Pending));
    let mut messages = vec![];
    loop {
        match stream.poll().unwrap() {
            Poll::Message(m) => messages.push(m.data),
            Poll::Pending => (),
            Poll::Closed => break,
        }
    }
    assert_eq!(messages, vec!["x"]);
    server.join().unwrap();
}
#[test]
fn rejects_wrong_status_mime_encoding_and_ambiguous_framing() {
    for (status, headers) in [
        (
            "302 Found",
            "Content-Type: text/event-stream\r\nLocation: http://other.invalid/\r\n",
        ),
        ("200 OK", "Content-Type: application/json\r\n"),
        (
            "200 OK",
            "Content-Type: text/event-stream\r\nContent-Type: text/event-stream\r\n",
        ),
        (
            "200 OK",
            "Content-Type: text/event-stream\r\nContent-Encoding: gzip\r\n",
        ),
        (
            "200 OK",
            "Content-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nContent-Length: 9\r\n",
        ),
    ] {
        let (client, server) = server(format!("HTTP/1.1 {status}\r\n{headers}\r\n").into_bytes());
        assert!(
            client
                .open_events("/event?directory=%2Fworkspace", Duration::from_secs(2))
                .is_err()
        );
        server.join().unwrap();
    }
    for body in [
        "9\ndata: x\n\n\r\n0\r\n\r\n",
        "9\r\ndata: x",
        "0\r\nAuthorization: secret\r\n\r\n",
    ] {
        let (client,server)=server(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{body}").into_bytes());
        let mut stream = client
            .open_events("/event?directory=%2Fworkspace", Duration::from_secs(2))
            .unwrap();
        loop {
            match stream.poll() {
                Err(_) => break,
                Ok(Poll::Closed) => panic!("malformed framing accepted"),
                _ => (),
            }
        }
        assert!(matches!(stream.poll().unwrap(), Poll::Closed));
        server.join().unwrap();
    }
}
#[test]
fn idle_is_pollable_but_total_deadline_closes_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        http::read_request(&mut BufReader::new(&mut socket)).unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
            .unwrap();
        thread::sleep(Duration::from_millis(400));
    });
    let mut stream = client
        .open_events("/event", Duration::from_millis(250))
        .unwrap();
    let start = Instant::now();
    assert!(matches!(stream.poll().unwrap(), Poll::Pending));
    assert!(start.elapsed() < Duration::from_millis(200));
    loop {
        if let Err(e) = stream.poll() {
            assert_eq!(e, http::Error::Timeout);
            break;
        }
    }
    assert!(matches!(stream.poll().unwrap(), Poll::Closed));
    server.join().unwrap();
    assert!(
        client
            .open_events("//other", Duration::from_secs(1))
            .is_err()
    );
    assert!(client.open_events("/event", Duration::ZERO).is_err());
    assert!(
        client
            .open_events("/event", Duration::from_secs(901))
            .is_err()
    );
}
