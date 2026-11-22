use codetether_api::redis::{Client, Endpoint, Error, Reply, encode_command, read_reply};
use std::{
    io::{BufReader, Cursor, Write},
    net::TcpListener,
    thread,
};

#[test]
fn encodes_binary_commands_without_inline_interpolation() {
    let bytes = encode_command(&[b"SET", b"key\r\n", b"\0value"]).unwrap();
    assert_eq!(
        bytes,
        b"*3\r\n$3\r\nSET\r\n$5\r\nkey\r\n\r\n$6\r\n\0value\r\n"
    );
    let reply = read_reply(&mut Cursor::new(bytes)).unwrap();
    assert!(
        reply
            == Reply::Array(Some(vec![
                Reply::Bulk(Some(b"SET".to_vec())),
                Reply::Bulk(Some(b"key\r\n".to_vec())),
                Reply::Bulk(Some(b"\0value".to_vec()))
            ]))
    );
}

#[test]
fn parses_nulls_integers_and_redacts_server_errors() {
    for (wire, expected) in [
        (b"$-1\r\n".as_slice(), Reply::Bulk(None)),
        (b"*-1\r\n", Reply::Array(None)),
        (b":-123\r\n", Reply::Integer(-123)),
        (b"+OK\r\n", Reply::Simple(b"OK".to_vec())),
        (
            b"-WRONGPASS private-sentinel\r\n",
            Reply::Error(Error::Authentication),
        ),
        (b"-WRONGTYPE secret-key\r\n", Reply::Error(Error::WrongType)),
    ] {
        assert!(read_reply(&mut Cursor::new(wire)).unwrap() == expected);
    }
}

#[test]
fn malformed_and_oversized_responses_do_not_allocate_unbounded_memory() {
    for wire in [
        "$8388609\r\n",
        "*100001\r\n",
        "$-2\r\n",
        "*-9\r\n",
        ":not-int\r\n",
        "$3\r\na",
        "+bare\n",
        "?unknown\r\n",
    ] {
        assert!(read_reply(&mut Cursor::new(wire)).is_err(), "{wire:?}");
    }
    let deep = format!("{}+OK\r\n", "*1\r\n".repeat(40));
    assert!(read_reply(&mut Cursor::new(deep)).is_err());
}

#[test]
fn connection_loss_after_send_is_indeterminate_and_not_retried() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(Endpoint::Tcp(listener.local_addr().unwrap())).unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let _ = read_reply(&mut BufReader::new(stream)).unwrap();
    });
    assert!(matches!(
        client.command(&[b"SET", b"key", b"value"]),
        Err(Error::OutcomeUnknown)
    ));
    server.join().unwrap();
}

#[test]
fn server_errors_do_not_echo_secrets() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(Endpoint::Tcp(listener.local_addr().unwrap())).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_reply(&mut BufReader::new(stream.try_clone().unwrap())).unwrap();
        stream.write_all(b"-ERR private-sentinel\r\n").unwrap();
    });
    let Err(error) = client.command(&[b"GET", b"key"]) else {
        panic!("expected error")
    };
    assert_eq!(error, Error::Server);
    assert!(!error.to_string().contains("private-sentinel"));
    server.join().unwrap();
    assert!(matches!(
        Client::new(Endpoint::Tcp("192.0.2.1:6379".parse().unwrap())),
        Err(Error::Configuration)
    ));
}

#[test]
fn subscription_framing_errors_are_terminal() {
    for malformed in [
        b"*3\r\n$7\r\nmessage\r\n$5\r\nother\r\n$1\r\nx\r\n".as_slice(),
        b"*3\r\n$7\r\nmessage\r\n$6\r\nevents\r\n$20\r\npartial",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut connection = BufReader::new(stream);
            read_reply(&mut connection).unwrap();
            connection
                .get_mut()
                .write_all(b"*3\r\n$9\r\nsubscribe\r\n$6\r\nevents\r\n:1\r\n")
                .unwrap();
            connection.get_mut().write_all(malformed).unwrap();
        });
        let mut sub = Client::new(Endpoint::Tcp(address))
            .unwrap()
            .subscribe("events")
            .unwrap();
        assert!(sub.receive(std::time::Duration::from_secs(1)).is_err());
        assert!(matches!(
            sub.receive(std::time::Duration::from_secs(1)),
            Err(Error::Unavailable)
        ));
        server.join().unwrap();
    }
}
