use codetether_api::{
    http::{self, client::LocalClient},
    identity::{
        keycloak_code::{self, Transaction},
        keycloak_refresh::Error,
        keycloak_revocation::Client,
    },
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
#[test]
fn rfc7636_vector_and_verifier_bounds() {
    assert_eq!(keycloak_code::challenge(VERIFIER).unwrap(), CHALLENGE);
    for verifier in ["x".repeat(42), "x".repeat(129), format!("{}=", VERIFIER)] {
        assert!(keycloak_code::challenge(&verifier).is_err());
    }
    assert!(keycloak_code::challenge(&"x".repeat(128)).is_ok());
}
#[test]
fn code_exchange_binds_saved_redirect_and_proof_and_returns_unverified_tokens() {
    for (status, body, valid) in [
        (
            200,
            r#"{"access_token":"unverified-access","refresh_token":"unverified-refresh","id_token":"unverified-id","token_type":"Bearer","expires_in":300}"#,
            true,
        ),
        (
            200,
            r#"{"access_token":"access","refresh_token":"refresh","token_type":"Bearer","expires_in":300}"#,
            false,
        ),
        (302, "secret-provider-error", false),
        (400, "secret-provider-error", false),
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
            assert_eq!(request.target, "/realms/test/protocol/openid-connect/token");
            assert_eq!(
                String::from_utf8(request.body).unwrap(),
                format!(
                    "grant_type=authorization_code&code=code%2B%26&redirect_uri=https%3A%2F%2Fapp.example%2Fcallback&code_verifier={VERIFIER}&client_id=client&client_secret=secret%26"
                )
            );
            write!(socket,"HTTP/1.1 {status} Status\r\nContent-Length: {}\r\nLocation: https://untrusted.example/\r\n\r\n{body}",body.len()).unwrap();
        });
        let response = keycloak_code::exchange(
            &gateway,
            Client {
                realm: "test",
                client_id: "client",
                secret: Some("secret&"),
            },
            Transaction {
                redirect_uri: "https://app.example/callback",
                expected_challenge: CHALLENGE,
            },
            "code+&",
            VERIFIER,
            || true,
        );
        if valid {
            let response = response.unwrap();
            assert_eq!(
                response.tokens().access_token().unwrap(),
                "unverified-access"
            );
            assert_eq!(response.id_token().unwrap(), "unverified-id");
        } else {
            assert!(response.is_err());
        }
        server.join().unwrap();
    }
}
#[test]
fn proof_and_redirect_rejections_do_not_contact_provider() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let gateway = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
    for (redirect, challenge) in [
        ("http://remote.example/callback", CHALLENGE),
        ("https://user@app.example/callback", CHALLENGE),
        ("https://app.example/#fragment", CHALLENGE),
        ("https://app.example/callback", "mismatch"),
    ] {
        assert!(
            keycloak_code::exchange(
                &gateway,
                Client {
                    realm: "test",
                    client_id: "client",
                    secret: None
                },
                Transaction {
                    redirect_uri: redirect,
                    expected_challenge: challenge
                },
                "code",
                VERIFIER,
                || panic!("must reject before authorization")
            )
            .is_err()
        );
    }
    assert!(matches!(
        keycloak_code::exchange(
            &gateway,
            Client {
                realm: "test",
                client_id: "client",
                secret: None
            },
            Transaction {
                redirect_uri: "https://app.example/callback",
                expected_challenge: CHALLENGE
            },
            "code",
            VERIFIER,
            || false
        ),
        Err(Error::Forbidden)
    ));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
