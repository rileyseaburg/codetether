use codetether_api::http::{Error, Response, read_request, write_response};
use std::io::{BufReader, Cursor, Read};

#[test]
fn length_framing_consumes_one_message_only() {
    let mut input=Cursor::new(b"POST /v1/a2a?x=1 HTTP/1.1\r\nHost: localhost:8003\r\nContent-Length: 3\r\nX-Test: \tvalue \t\r\n\r\nabcNEXT");
    let request = read_request(&mut input).unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path(), "/v1/a2a");
    assert_eq!(request.body, b"abc");
    assert_eq!(
        request.header_values("x-test").collect::<Vec<_>>(),
        [b"value".as_slice()]
    );
    let mut rest = String::new();
    input.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "NEXT");
}

#[test]
fn chunked_body_and_trailers_remain_separate() {
    let wire=b"POST / HTTP/1.1\r\nHost: [::1]:8003\r\nTransfer-Encoding: Chunked\r\n\r\n2;foo=bar;quoted=\"a;\\\"b\"\r\nhi\r\n3\r\nabc\r\n0\r\nX-Checksum: example\r\n\r\n";
    let request = read_request(&mut Cursor::new(wire)).unwrap();
    assert_eq!(request.body, b"hiabc");
    assert!(request.header_values("x-checksum").next().is_none());
    assert_eq!(request.trailers[0].name, "x-checksum");
    assert_eq!(request.trailers[0].value, b"example");
}

#[test]
fn rejects_conflicting_or_ambiguous_framing() {
    for headers in [
        "Host: localhost\r\nHost: other\r\n",
        "Host: localhost\r\nContent-Length: 0\r\ncontent-length: 0\r\n",
        "Host: localhost\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\n",
        "Host: localhost\r\nContent-Length: +1\r\n",
        "Host: localhost\r\nContent-Length: 0, 0\r\n",
        "Host: localhost\r\n Content-Length: 0\r\n",
        "Host: localhost\r\nContent-Length : 0\r\n",
        "Host: localhost\r\nAuthorization: a\r\nAuthorization: b\r\n",
        "Host: localhost\r\nTransfer-Encoding: chunked, chunked\r\n",
        "Host: localhost\r\nTransfer-Encoding: gzip\r\n",
        "Host: localhost\r\nX-Test: a\rb\r\n",
        "Host: localhost\r\nX-Test: a\0b\r\n",
        "Host: localhost,other\r\n",
        "",
    ] {
        let wire = format!("POST / HTTP/1.1\r\n{headers}\r\n");
        assert_eq!(
            read_request(&mut Cursor::new(wire)).err(),
            Some(Error::BadRequest),
            "{headers:?}"
        );
    }
}

#[test]
fn bounded_and_unsupported_requests_have_explicit_errors() {
    for (headers, error) in [
        ("Content-Length: 1048577", Error::PayloadTooLarge),
        (
            "Content-Length: 999999999999999999999999",
            Error::PayloadTooLarge,
        ),
        ("Transfer-Encoding: gzip, chunked", Error::UnsupportedCoding),
        ("Expect: 100-continue", Error::ExpectationFailed),
    ] {
        let wire = format!("POST / HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n\r\n");
        assert_eq!(read_request(&mut Cursor::new(wire)).err(), Some(error));
    }
    let wire = format!(
        "GET / HTTP/1.1\r\nHost: localhost\r\nX-Large: {}\r\n\r\n",
        "a".repeat(9000)
    );
    assert_eq!(
        read_request(&mut Cursor::new(wire)).err(),
        Some(Error::HeaderTooLarge)
    );
    for wire in ["GET / HTTP/2.0\r\n\r\n", "GET / HTTP/9.9\r\n\r\n"] {
        assert_eq!(
            read_request(&mut Cursor::new(wire)).err(),
            Some(Error::UnsupportedVersion)
        );
    }
}

#[test]
fn malformed_or_oversized_chunks_are_rejected() {
    for (chunks, error) in [
        ("-1\r\n", Error::BadRequest),
        ("z\r\n", Error::BadRequest),
        ("1;=value\r\na\r\n0\r\n\r\n", Error::BadRequest),
        ("1;quoted=\"open\r\na\r\n0\r\n\r\n", Error::BadRequest),
        ("2\r\na", Error::BadRequest),
        ("1\r\naXX", Error::BadRequest),
        ("100001\r\n", Error::PayloadTooLarge),
        ("0\r\nAuthorization: attacker\r\n\r\n", Error::BadRequest),
        ("0\r\nContent-Length: 1\r\n\r\n", Error::BadRequest),
    ] {
        let wire = format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n{chunks}"
        );
        assert_eq!(
            read_request(&mut Cursor::new(wire)).err(),
            Some(error),
            "{chunks:?}"
        );
    }
}

struct Fragments(Cursor<Vec<u8>>);
impl Read for Fragments {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let length = out.len().min(1);
        self.0.read(&mut out[..length])
    }
}
#[test]
fn fragments_and_http10_are_supported() {
    let wire = b"POST / HTTP/1.0\r\nContent-Length: 2\r\n\r\nhi".to_vec();
    let mut input = BufReader::new(Fragments(Cursor::new(wire)));
    assert_eq!(read_request(&mut input).unwrap().body, b"hi");
    for wire in [
        "GET / HTTP/1.1\nHost: localhost\n\n",
        "GET  / HTTP/1.1\r\n\r\n",
        "GET http://elsewhere/ HTTP/1.1\r\nHost: localhost\r\n\r\n",
        "GET /%xx HTTP/1.1\r\nHost: localhost\r\n\r\n",
        "GET /% HTTP/1.1\r\nHost: localhost\r\n\r\n",
    ] {
        assert!(read_request(&mut Cursor::new(wire)).is_err());
    }
}

#[test]
fn responses_use_byte_lengths_and_suppress_head_bodies() {
    let response = Response {
        status: 200,
        headers: vec![],
        body: "é🚀".as_bytes().to_vec(),
    };
    let mut bytes = Vec::new();
    write_response(&mut bytes, &response, false).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("Content-Length: 6\r\n"));
    assert!(bytes.ends_with("é🚀".as_bytes()));
    let mut head = Vec::new();
    write_response(&mut head, &response, true).unwrap();
    assert!(String::from_utf8_lossy(&head).contains("Content-Length: 6\r\n"));
    assert!(head.ends_with(b"\r\n\r\n"));
    let mut bytes = Vec::new();
    write_response(
        &mut bytes,
        &Response {
            status: 204,
            ..response
        },
        false,
    )
    .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("Content-Length"));
    assert!(bytes.ends_with(b"\r\n\r\n"));
}

#[test]
fn response_splitting_and_handler_framing_are_rejected_before_writing() {
    for (name, value) in [
        ("X-Test", "a\r\nInjected: true"),
        ("Bad Name", "value"),
        ("Content-Length", "99"),
        ("Transfer-Encoding", "chunked"),
        ("Connection", "keep-alive"),
    ] {
        let response = Response {
            status: 200,
            headers: vec![(name.into(), value.into())],
            body: vec![],
        };
        let mut bytes = Vec::new();
        assert!(write_response(&mut bytes, &response, false).is_err());
        assert!(bytes.is_empty());
    }
}
