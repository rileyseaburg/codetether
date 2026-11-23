use codetether_api::{
    http::{self, client::LocalClient},
    identity::keycloak_service_account::{self as oauth, Account, Error},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn account() -> Account<'static> {
    Account {
        realm: "master",
        client_id: "client+ &",
        secret: "secret+=&/é",
    }
}
#[test]
fn service_grant_encodes_credentials_and_returns_guarded_token() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.target, "/realms/master/protocol/openid-connect/token");
        assert!(
            req.headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("content-type")
                    && h.value == b"application/x-www-form-urlencoded")
        );
        assert_eq!(req.body,b"grant_type=client_credentials&client_id=client%2B%20%26&client_secret=secret%2B%3D%26%2F%C3%A9");
        let body = r#"{"access_token":"synthetic-token","token_type":"bearer","expires_in":300,"refresh_token":"never-retained"}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let mut checks = 0;
    let token = oauth::exchange(&client, account(), || {
        checks += 1;
        true
    })
    .unwrap();
    assert_eq!(checks, 2);
    assert!(token.is_valid());
    assert_eq!(token.bearer().unwrap(), "synthetic-token");
    assert!(token.client(&client).is_ok());
    server.join().unwrap();
}
#[test]
fn denial_bad_responses_and_post_exchange_revocation_never_refresh_or_release() {
    for (status, body, revoke, expected) in [
        (401, "", false, Error::Rejected(401)),
        (302, "", false, Error::Unavailable),
        (500, "", false, Error::Unavailable),
        (200, "{}", false, Error::Unavailable),
        (
            200,
            r#"{"access_token":"token","token_type":"Bearer","expires_in":30}"#,
            false,
            Error::Expired,
        ),
        (
            200,
            r#"{"access_token":"token","token_type":"Bearer","expires_in":300}"#,
            true,
            Error::Forbidden,
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            write!(
                stream,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            drop(stream);
            std::thread::sleep(Duration::from_millis(20));
            listener.set_nonblocking(true).unwrap();
            assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        });
        let mut calls = 0;
        let error = oauth::exchange(&client, account(), || {
            calls += 1;
            !revoke || calls == 1
        })
        .err()
        .unwrap();
        assert_eq!(error, expected);
        server.join().unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    assert_eq!(
        oauth::exchange(&client, account(), || false).err().unwrap(),
        Error::Forbidden
    );
    assert_eq!(
        oauth::exchange(
            &client,
            Account {
                realm: "../master",
                ..account()
            },
            || panic!()
        )
        .err()
        .unwrap(),
        Error::Invalid
    );
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}
