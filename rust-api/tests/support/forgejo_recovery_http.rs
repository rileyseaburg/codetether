use super::Database;
use codetether_api::{
    forgejo::config::Config,
    http::Request,
    json::{self, Value},
    postgres::{
        conversation_runtime::{Authenticate, Runtime},
        forgejo_recovery_http,
    },
};
use std::{
    fs,
    io::{BufReader, Write},
    net::TcpListener,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
pub(super) fn exercise<A: Authenticate>(
    db: &Database,
    runtime: &Runtime<A>,
    allowed: &AtomicBool,
    dir: &Path,
) {
    let mut c = db.connect();
    c.batch("CREATE TABLE forgejo_webhook_deliveries(delivery_key TEXT PRIMARY KEY,repo TEXT,issue_number INTEGER,event TEXT,claimed_at TIMESTAMPTZ DEFAULT now()); INSERT INTO forgejo_webhook_deliveries(delivery_key,repo,issue_number,event) VALUES('owner/repo#7:issues:body','owner/repo',7,'issues')").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let peer = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        for _ in 0..2 {
            for (path, body) in [
                (
                    "/api/v1/repos/owner/repo/agent/tasks?issue_index=7&limit=1",
                    r#"{"tasks":[],"total_count":0}"#,
                ),
                (
                    "/api/v1/repos/owner/repo/issues/7",
                    r#"{"number":7,"state":"open","body":"@codetether fix this","user":{"login":"human"}}"#,
                ),
                ("/api/v1/repos/owner/repo", r#"{"full_name":"owner/repo"}"#),
            ] {
                let deadline = Instant::now() + Duration::from_secs(20);
                let socket = loop {
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "missing {path}");
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) => panic!("{e}"),
                    }
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(socket);
                let request = codetether_api::http::read_request(&mut reader).unwrap();
                assert_eq!(request.target, path);
                assert!(
                    request
                        .headers
                        .iter()
                        .any(|h| h.name.eq_ignore_ascii_case("authorization")
                            && h.value == b"token service-credential")
                );
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        }
    });
    let path = dir.join("recovery.json");
    let source = format!(
        r#"{{"address":"{address}","forgejo_token_file":"{}","service_token_file":"{}","interval_seconds":5,"bindings":[],"issue_repositories":[{{"tenant_id":"issue-a","workspace_id":"issue-workspace","repository":"owner/repo","worker":"worker","model":"provider:model","clone_url":"https://forge.example/owner/repo.git"}}]}}"#,
        dir.join("service").display(),
        dir.join("service").display()
    );
    fs::write(&path, &source).unwrap();
    let mut request = Request {
        method: "POST".into(),
        target: forgejo_recovery_http::PATH.into(),
        headers: vec![],
        trailers: vec![],
        body: br#"{"delivery_key":"owner/repo#7:issues:body"}"#.to_vec(),
    };
    let call = |request: &Request| {
        forgejo_recovery_http::handle(runtime, request, || Config::load(&path).map(Some))
    };
    allowed.store(false, Ordering::SeqCst);
    assert_eq!(call(&request).status, 403);
    allowed.store(true, Ordering::SeqCst);
    let dry = call(&request);
    assert_eq!(dry.status, 200);
    let Value::Object(fields) = json::parse(std::str::from_utf8(&dry.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(fields["eligible"], Value::Bool(true));
    assert_eq!(fields["queued"], Value::Bool(false));
    assert_eq!(c.query("SELECT count(*)::text FROM forgejo_issue_inbox WHERE delivery_key='owner/repo#7:issues:body'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    request.body = br#"{"delivery_key":"owner/repo#7:issues:body","enqueue":true}"#.to_vec();
    let queued = call(&request);
    assert_eq!(queued.status, 200);
    assert!(
        String::from_utf8(queued.body)
            .unwrap()
            .contains("\"queued\":true")
    );
    peer.join().unwrap();
    let replay = call(&request);
    assert_eq!(replay.status, 200);
    assert!(
        String::from_utf8(replay.body)
            .unwrap()
            .contains("existing-native-receipt")
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM tasks", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    request.body = br#"{"delivery_key":"owner/repo#7:issues:body","tenant_id":"other"}"#.to_vec();
    assert_eq!(
        forgejo_recovery_http::handle(runtime, &request, || panic!(
            "invalid request loaded configuration"
        ))
        .status,
        400
    );
    c.batch("DELETE FROM forgejo_issue_inbox WHERE delivery_key='owner/repo#7:issues:body'; DROP TABLE forgejo_webhook_deliveries").unwrap();
}
