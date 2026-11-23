use codetether_api::{
    http::{self, client::LocalClient},
    identity::keycloak_revocation::{self, Client, Error, TokenType},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};

#[test]
fn revocation_uses_encoded_form_and_exact_status_without_redirects() {
    for (status, public) in [
        (200, false),
        (200, true),
        (400, false),
        (401, false),
        (302, false),
        (503, false),
        (204, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let gateway =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = http::read_request(&mut BufReader::new(&mut socket)).unwrap();
            assert_eq!(request.method, "POST");
            assert_eq!(
                request.target,
                "/realms/tenant/protocol/openid-connect/revoke"
            );
            assert_eq!(
                request.header_values("content-type").next(),
                Some(b"application/x-www-form-urlencoded".as_slice())
            );
            let expected = if public {
                "token=a%2Bb%26%3D%25&token_type_hint=access_token&client_id=client%20one"
            } else {
                "token=a%2Bb%26%3D%25&token_type_hint=refresh_token&client_id=client%20one&client_secret=s%26%3D%2B%C3%A9"
            };
            assert_eq!(request.body, expected.as_bytes());
            let body = "response-may-contain-provider-secrets";
            write!(socket,"HTTP/1.1 {status} Result\r\nContent-Length: {}\r\nLocation: https://untrusted.example/revoke\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        });
        let result = keycloak_revocation::revoke(
            &gateway,
            Client {
                realm: "tenant",
                client_id: "client one",
                secret: if public { None } else { Some("s&=+é") },
            },
            "a+b&=%",
            if public {
                TokenType::Access
            } else {
                TokenType::Refresh
            },
            || true,
        );
        match status {
            200 => assert!(result.is_ok()),
            400..=499 => assert!(matches!(result,Err(Error::Rejected(n)) if n==status)),
            _ => assert!(matches!(result, Err(Error::OutcomeUnknown))),
        }
        server.join().unwrap();
    }
}
#[test]
fn invalid_or_unauthorized_revocation_never_connects() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let gateway = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
    for (realm, token) in [
        ("../foreign", "token"),
        ("tenant", ""),
        ("tenant", "bad\ntoken"),
    ] {
        assert!(matches!(
            keycloak_revocation::revoke(
                &gateway,
                Client {
                    realm,
                    client_id: "client",
                    secret: None
                },
                token,
                TokenType::Access,
                || panic!("invalid input must precede authorization")
            ),
            Err(Error::Invalid)
        ));
    }
    assert!(matches!(
        keycloak_revocation::revoke(
            &gateway,
            Client {
                realm: "tenant",
                client_id: "client",
                secret: None
            },
            "token",
            TokenType::Refresh,
            || false
        ),
        Err(Error::Forbidden)
    ));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
#[test]
fn disconnected_provider_has_unknown_outcome() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let gateway = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let _ = http::read_request(&mut BufReader::new(&mut socket)).unwrap();
    });
    assert!(matches!(
        keycloak_revocation::revoke(
            &gateway,
            Client {
                realm: "tenant",
                client_id: "client",
                secret: None
            },
            "token",
            TokenType::Refresh,
            || true
        ),
        Err(Error::OutcomeUnknown)
    ));
    server.join().unwrap();
}
