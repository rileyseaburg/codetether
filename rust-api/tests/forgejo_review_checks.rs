use codetether_api::{
    forgejo::{client::Client, publisher::Error},
    http,
    json::{self, Object, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
};
const SHA: &str = "1234567890123456789012345678901234567890";
fn status(id: u64, context: &str, state: &str) -> Value {
    Value::Object(Object::from([
        ("id".into(), id.into()),
        ("context".into(), Value::String(context.into())),
        ("status".into(), Value::String(state.into())),
        ("description".into(), Value::String("Evidence".into())),
    ]))
}
fn page(sha: &str, count: u64, rows: Vec<Value>) -> Value {
    Value::Object(Object::from([
        ("sha".into(), Value::String(sha.into())),
        ("total_count".into(), count.into()),
        ("statuses".into(), Value::Array(rows)),
    ]))
}
fn serve(pages: Vec<Value>) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "owner/repo", 7).unwrap();
    let server = thread::spawn(move || {
        for (index, page) in pages.into_iter().enumerate() {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(
                request.target,
                format!(
                    "/api/v1/repos/owner/repo/commits/{SHA}/status?page={}&limit=50",
                    index + 1
                )
            );
            let body = json::encode(&page);
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, server)
}
#[test]
fn complete_scan_filters_self_checks_after_counting_them() {
    let (client, server) = serve(vec![
        page(SHA, 2, vec![status(1, "CodeTether / Review", "pending")]),
        page(SHA, 2, vec![status(2, "CI", "failure")]),
        page(SHA, 2, vec![]),
    ]);
    let mut authorizations = 0;
    let checks = client
        .review_checks(SHA, || {
            authorizations += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(authorizations, 3);
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["status"], Value::String("failure".into()));
    assert!(!checks[0].contains_key("id"));
    server.join().unwrap();
    let (client, server) = serve(vec![page("", 0, vec![])]);
    assert!(client.review_checks(SHA, || Ok(())).unwrap().is_empty());
    server.join().unwrap();
}
#[test]
fn refuses_truncated_changed_or_duplicate_status_sets() {
    for pages in [
        vec![page(SHA, 1, vec![])],
        vec![page("wrong", 0, vec![])],
        vec![page("wrong", 1, vec![status(1, "CI", "success")])],
        vec![
            page(SHA, 1, vec![status(1, "CI", "success")]),
            page(SHA, 2, vec![]),
        ],
        vec![
            page(SHA, 2, vec![status(1, "CI", "success")]),
            page(SHA, 2, vec![status(1, "other", "success")]),
        ],
        vec![
            page(SHA, 2, vec![status(1, "CI", "success")]),
            page(SHA, 2, vec![status(2, "CI", "success")]),
        ],
        vec![page(SHA, 1, vec![status(1, "CI", "unknown")])],
    ] {
        let (client, server) = serve(pages);
        assert!(client.review_checks(SHA, || Ok(())).is_err());
        server.join().unwrap();
    }
}
#[test]
fn authorization_loss_stops_paging() {
    let (client, server) = serve(vec![page(SHA, 2, vec![status(1, "CI", "pending")])]);
    let mut calls = 0;
    assert!(matches!(
        client.review_checks(SHA, || {
            calls += 1;
            if calls == 1 {
                Ok(())
            } else {
                Err(Error::Invalid)
            }
        }),
        Err(Error::Invalid)
    ));
    server.join().unwrap();
}
