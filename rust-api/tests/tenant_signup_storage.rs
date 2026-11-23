use codetether_api::{
    http::{self, client::LocalClient},
    json::{self, Value},
    tenant_signup::{Input, storage},
    vault::Store,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
#[test]
fn lost_write_receipt_recovers_exact_attempt_without_another_write() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let store = Store::new(
        LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap(),
        "synthetic-token".into(),
        "secret".into(),
    )
    .unwrap();
    let attempt=Input::parse(br#"{"org_name":"Example Inc","admin_email":"owner@example.test","admin_password":"synthetic-password","plan":"pro"}"#).unwrap().new_attempt().unwrap();
    let reference = storage::reference(&store, &attempt).unwrap();
    let expected = reference.reference();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.target, expected.trim_end_matches("?version=1"));
        let Value::Object(body) = json::parse(std::str::from_utf8(&req.body).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            body.get("options"),
            Some(&json::parse(r#"{"cas":0}"#).unwrap())
        );
        // Vault committed, but the client never received its response.
        drop(stream);
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let req = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        assert_eq!(req.method, "GET");
        assert_eq!(req.target, expected);
        let body = format!(
            r#"{{"data":{{"data":{},"metadata":{{"version":1,"destroyed":false,"deletion_time":""}}}}}}"#,
            json::encode(body.get("data").unwrap())
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    assert!(matches!(
        storage::save(&store, &attempt, || true),
        Err(storage::Error::Vault(codetether_api::vault::Error::Unknown))
    ));
    let recovered = storage::load(&store, &reference, || true).unwrap().unwrap();
    assert_eq!(recovered.operation_id, attempt.operation_id);
    assert_eq!(recovered.user_id, attempt.user_id);
    assert_eq!(recovered.tenant_id, attempt.tenant_id);
    assert_eq!(recovered.slug, attempt.slug);
    assert_eq!(recovered.input.plan, attempt.input.plan);
    assert_eq!(recovered.input.password(), attempt.input.password());
    assert_eq!(recovered.api_secret(), attempt.api_secret());
    server.join().unwrap();
}
#[test]
fn authorization_and_version_checks_prevent_io() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let store = Store::new(
        LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap(),
        "synthetic-token".into(),
        "secret".into(),
    )
    .unwrap();
    let attempt =
        Input::parse(br#"{"org_name":"Example","admin_email":"a@b","admin_password":"password"}"#)
            .unwrap()
            .new_attempt()
            .unwrap();
    let version = storage::reference(&store, &attempt).unwrap();
    assert!(matches!(
        storage::save(&store, &attempt, || false),
        Err(storage::Error::Vault(
            codetether_api::vault::Error::Forbidden
        ))
    ));
    assert!(matches!(
        storage::load(&store, &version, || false),
        Err(storage::Error::Vault(
            codetether_api::vault::Error::Forbidden
        ))
    ));
    let newer = store
        .version(&format!("signup-attempts/{}", attempt.operation_id), 2)
        .unwrap();
    assert!(matches!(
        storage::load(&store, &newer, || panic!("invalid version")),
        Err(storage::Error::Invalid)
    ));
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}
