use codetether_api::{
    http::{self, client::LocalClient},
    identity::{
        keycloak_refresh::{self, Error},
        keycloak_revocation::Client,
    },
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
fn run(status: u16, body: &str) -> Result<keycloak_refresh::Candidate, Error> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let gateway = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let body = body.to_owned();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let request = http::read_request(&mut BufReader::new(&mut socket)).unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.target, "/realms/test/protocol/openid-connect/token");
        assert_eq!(
            request.header_values("content-type").next(),
            Some(b"application/x-www-form-urlencoded".as_slice())
        );
        assert_eq!(request.body,b"grant_type=refresh_token&refresh_token=old%2B%26%25&client_id=web%20client&client_secret=s%3D%26");
        write!(socket,"HTTP/1.1 {status} Status\r\nLocation: https://untrusted.example/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    });
    let result = keycloak_refresh::exchange(
        &gateway,
        Client {
            realm: "test",
            client_id: "web client",
            secret: Some("s=&"),
        },
        "old+&%",
        || true,
    );
    server.join().unwrap();
    result
}
#[test]
fn rotating_response_remains_unverified_credentials() {
    let candidate=run(200,r#"{"token_type":"Bearer","access_token":"unverified.jwt.value","refresh_token":"rotated","expires_in":300}"#).unwrap();
    assert_eq!(candidate.access_token().unwrap(), "unverified.jwt.value");
    assert_eq!(candidate.refresh_token().unwrap(), "rotated");
}
#[test]
fn rejects_missing_rotation_bad_types_and_invalid_lifetimes() {
    for body in [
        r#"{"token_type":"Bearer","access_token":"access","expires_in":300}"#,
        r#"{"token_type":"Bearer","access_token":"access","refresh_token":"old+&%","expires_in":300}"#,
        r#"{"token_type":"Bearer","access_token":"access","refresh_token":"access","expires_in":300}"#,
        r#"{"token_type":"DPoP","access_token":"access","refresh_token":"new","expires_in":300}"#,
        r#"{"token_type":"Bearer","access_token":"access","refresh_token":"new","expires_in":"300"}"#,
        r#"{"token_type":"Bearer","access_token":"access","refresh_token":"new","expires_in":0}"#,
        r#"{"token_type":"Bearer","access_token":"access","refresh_token":"new","expires_in":86401}"#,
        r#"{"token_type":"Bearer","access_token":"access token","refresh_token":"new","expires_in":300}"#,
        r#"[]"#,
    ] {
        assert!(matches!(run(200, body), Err(Error::InvalidResponse)));
    }
}
#[test]
fn provider_errors_do_not_expose_body_or_follow_redirects() {
    for status in [400, 401, 403, 302, 503] {
        let result = run(status, "provider-secret");
        match status {
            400..=499 => assert!(matches!(result,Err(Error::Rejected(n)) if n==status)),
            _ => assert!(matches!(result, Err(Error::OutcomeUnknown))),
        }
    }
}
#[test]
fn invalid_and_denied_requests_never_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let gateway = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
    assert!(matches!(
        keycloak_refresh::exchange(
            &gateway,
            Client {
                realm: "../other",
                client_id: "client",
                secret: None
            },
            "old",
            || panic!()
        ),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        keycloak_refresh::exchange(
            &gateway,
            Client {
                realm: "test",
                client_id: "client",
                secret: None
            },
            "old",
            || false
        ),
        Err(Error::Forbidden)
    ));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
