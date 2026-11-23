use super::*;
fn page(session: &str, tenant: &str, version: &str, next: &str) -> Value {
    json::parse(&format!(r#"{{"apiVersion":"serving.knative.dev/v1","kind":"ServiceList","metadata":{{"resourceVersion":"{version}","continue":"{next}"}},"items":[{{"apiVersion":"serving.knative.dev/v1","kind":"Service","metadata":{{"name":"codetether-session-{session}","namespace":"workers","uid":"uid-{session}","resourceVersion":"10","generation":1,"creationTimestamp":"2026-01-01T00:00:00Z","labels":{{"codetether.run/session":"{session}","codetether.run/tenant":"{tenant}","codetether.run/codebase":"w1"}}}}}}]}}"#)).unwrap()
}
#[test]
fn pagination_retains_snapshot_and_rejects_duplicates() {
    let mut p = Pager::new("workers", "t1", 1).unwrap();
    let first = p.accept(&page("s1", "t1", "42", "next")).unwrap();
    assert_eq!(first[0].observation.uid, "uid-s1");
    assert!(!p.complete());
    assert!(matches!(
        p.accept(&page("s2", "t1", "43", "")),
        Err(Error::Inconsistent)
    ));
    assert!(matches!(
        p.accept(&page("s1", "t1", "42", "")),
        Err(Error::Inconsistent)
    ));
    assert!(matches!(
        p.accept(&page("s2", "t1", "42", "next")),
        Err(Error::Inconsistent)
    ));
    assert_eq!(
        p.accept(&page("s2", "t1", "42", "")).unwrap()[0].workspace,
        "w1"
    );
    assert!(p.complete());
    assert_eq!(p.resource_version(), Some("42"));
}
#[test]
fn bad_ownership_does_not_advance_cursor() {
    let mut p = Pager::new("workers", "t1", 1).unwrap();
    assert!(matches!(
        p.accept(&page("s1", "t2", "42", "")),
        Err(Error::Forbidden)
    ));
    assert_eq!(p.resource_version(), None);
    let body = json::encode(&page("s1", "t1", "42", "")).replace("2026-01-01T00:00:00Z", "invalid");
    assert!(p.accept(&json::parse(&body).unwrap()).is_err());
    assert!(!p.complete());
}
#[test]
fn transport_encodes_continuation_and_preserves_expiry() {
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        time::Duration,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let server =
        std::thread::spawn(move || {
            for index in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let req = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
                assert_eq!(req.method, "GET");
                assert!(req.target.contains(
                    "labelSelector=codetether.run%2Ftenant%3Dt1%2Ccodetether.run%2Fsession"
                ));
                if index == 0 {
                    let body = json::encode(&page("s1", "t1", "42", "a+/="));
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                } else {
                    assert!(req.target.ends_with("continue=a%2B%2F%3D"));
                    write!(stream, "HTTP/1.1 410 Gone\r\nContent-Length: 0\r\n\r\n").unwrap();
                }
            }
        });
    let mut p = Pager::new("workers", "t1", 1).unwrap();
    assert_eq!(p.next(&client, || true).unwrap().len(), 1);
    assert!(matches!(p.next(&client, || true), Err(Error::Expired)));
    assert!(!p.complete());
    server.join().unwrap();
    assert!(matches!(p.next(&client, || false), Err(Error::Forbidden)));
}
