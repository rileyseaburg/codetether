use super::*;
use codetether_api::{
    http::{self, Request},
    json::{self, Object, Value},
    policy::{Opa, Rule, access::IdentityVerifier, input::RoleConfig},
    postgres::{loop_http::Services, usage, voice_http},
    protocol::rpc::tasks::AccessError,
};
use std::{
    cell::Cell,
    io::{BufReader, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
fn obj(text: &str) -> Object {
    let Value::Object(o) = json::parse(text).unwrap() else {
        panic!()
    };
    o
}
struct Identity {
    user: Object,
    calls: Cell<usize>,
    fail_at: usize,
}
impl IdentityVerifier for Identity {
    fn verify(&self) -> Result<Object, AccessError> {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        if n >= self.fail_at {
            Err(AccessError::Unauthenticated)
        } else {
            Ok(self.user.clone())
        }
    }
}
fn identity(tenant: &str) -> Identity {
    Identity {
        user: obj(&format!(
            r#"{{"user_id":"voice-user","roles":["admin"],"tenant_id":"{tenant}","auth_source":"keycloak"}}"#
        )),
        calls: Cell::new(0),
        fail_at: usize::MAX,
    }
}
struct Policy(std::process::Child);
impl Drop for Policy {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Fixture {
    addr: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<(String, Object)>>>,
    room: Arc<Mutex<Option<Object>>>,
    fail: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Fixture {
    fn new(database: usage::Config) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let room = Arc::new(Mutex::new(None));
        let current = room.clone();
        let fail = Arc::new(AtomicBool::new(false));
        let failing = fail.clone();
        let thread = thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let (socket, _) = match listener.accept() {
                    Ok(s) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(e) => panic!("{e}"),
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(socket);
                let request = http::read_request(&mut reader).unwrap();
                let body = obj(std::str::from_utf8(&request.body).unwrap());
                recorded
                    .lock()
                    .unwrap()
                    .push((request.target.clone(), body.clone()));
                let method = request.target.rsplit('/').next().unwrap();
                if method == "CreateRoom"
                    && let Some(Value::String(metadata)) = body.get("metadata")
                    && obj(metadata).get("workspace_id") == Some(&Value::String("voice-w".into()))
                {
                    // A second transaction cannot transfer either target while
                    // room creation holds the verified ownership snapshot.
                    for sql in [
                        "UPDATE workspaces SET tenant_id='voice-b' WHERE id='voice-w'",
                        "UPDATE sessions SET workspace_id='foreign-w' WHERE id='voice-s'",
                    ] {
                        let mut probe = database.connect().unwrap();
                        probe.batch("SET lock_timeout='50ms'").unwrap();
                        assert!(
                            matches!(probe.batch(sql), Err(codetether_api::postgres::Error::Server(code)) if code == *b"55P03"),
                            "target was not locked"
                        );
                    }
                }

                let mut room = current.lock().unwrap();
                let response=match method {
                    "CreateRoom"=>{let mut value=body.clone();value.insert("sid".into(),Value::String("RM_1".into()));value.insert("creationTime".into(),Value::String("100".into()));value.insert("numParticipants".into(),Value::from(2u64));*room=Some(value.clone());Value::Object(value)},
                    "CreateDispatch"=>{let mut value=body.clone();value.insert("id".into(),Value::String("AD_1".into()));Value::Object(value)},
                    "ListRooms"=>Value::Object(Object::from([("rooms".into(),Value::Array(room.iter().cloned().map(Value::Object).collect()))])),
                    "ListParticipants"=>json::parse(r#"{"participants":[{"kind":"AGENT","attributes":{"lk.agent.state":"speaking"}}]}"#).unwrap(),
                    "DeleteRoom"=>{*room=None;Value::Object(Object::new())},_=>panic!("unexpected {method}"),
                };
                let response = json::encode(&response);
                let status = if failing.load(Ordering::SeqCst) && method == "CreateDispatch" {
                    503
                } else {
                    200
                };
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            }
        });
        Self {
            addr,
            stop,
            requests,
            room,
            fail,
            thread: Some(thread),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
    }
}
fn request(method: &str, path: &str, body: &str) -> Request {
    http::read_request(&mut BufReader::new(
        format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    ))
    .unwrap()
}
pub fn run() {
    let db = Database::start_transport(true);
    let database = usage::Config {
        endpoint: db.endpoint(),
        password: None,
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::from_config(&database).unwrap(),
        &codetether_api::migrations::bundled(),
    )
    .unwrap();
    let mut conn = db.connect();
    conn.batch("INSERT INTO tenants(id,realm_name) VALUES ('voice-a','voice-a'),('voice-b','voice-b'); INSERT INTO workers(worker_id,name,tenant_id) VALUES ('worker-a','Worker A','voice-a'),('worker-b','Worker B','voice-b'); INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('voice-w','Voice','/voice','voice-a','worker-a'),('foreign-w','Foreign','/foreign','voice-b','worker-b'); INSERT INTO sessions(id,workspace_id,tenant_id) VALUES ('voice-s','voice-w','voice-a'),('foreign-s','foreign-w','voice-b'),('conflict-s','voice-w','voice-b')").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let mut policy = Policy(
        Command::new("opa")
            .args([
                "run",
                "--server",
                "--addr",
                &addr.to_string(),
                "--log-level",
                "error",
            ])
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let opa = Opa::new(addr).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while opa.evaluate(Rule::Access, &Object::new()).is_err() {
        assert!(policy.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    let roles = RoleConfig::default();
    let fixture = Fixture::new(database.clone());
    let config = voice_http::Config::new(
        fixture.addr,
        "test-key",
        b"test-secret",
        "wss://voice.example",
        "codetether-voice-agent",
    )
    .unwrap();
    let call = |method: &str, path: &str, body: &str, who: &Identity| {
        voice_http::handle(
            &request(method, path, body),
            who,
            Services {
                database: &database,
                opa: &opa,
                roles: &roles,
            },
            Some(&config),
        )
    };
    let owner = identity("voice-a");
    for (body, status) in [
        (r#"{"session_id":"foreign-s"}"#, 404),
        (r#"{"session_id":"conflict-s"}"#, 404),
        (r#"{"workspace_id":"foreign-w"}"#, 404),
        (
            r#"{"session_id":"voice-s","workspace_id":"foreign-w"}"#,
            404,
        ),
        (r#"{"workspace_id":"voice-w","worker_id":"wrong"}"#, 404),
        (r#"{"worker_id":"worker-a"}"#, 400),
        (r#"{"voice":"unknown"}"#, 400),
    ] {
        assert_eq!(
            call("POST", "/v1/voice/sessions", body, &owner).status,
            status,
            "{body}"
        );
    }
    assert!(fixture.requests.lock().unwrap().is_empty());
    let result = call(
        "POST",
        "/v1/voice/sessions",
        r#"{"session_id":"voice-s","worker_id":"worker-a","user_id":"spoofed"}"#,
        &owner,
    );
    assert_eq!(
        result.status,
        200,
        "{}",
        String::from_utf8_lossy(&result.body)
    );
    let result = obj(std::str::from_utf8(&result.body).unwrap());
    let Value::String(room) = &result["room_name"] else {
        panic!()
    };
    assert_eq!(result["user_id"], Value::String("voice-user".into()));
    assert!(result.contains_key("access_token"));
    let requests = fixture.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let Value::String(meta) = &requests[1].1["metadata"] else {
        panic!()
    };
    let meta = obj(meta);
    assert_eq!(meta["workspace_id"], Value::String("voice-w".into()));
    assert_eq!(meta["tenant_id"], Value::String("voice-a".into()));
    assert_eq!(meta["user_id"], Value::String("voice-user".into()));
    drop(requests);
    let path = format!("/v1/voice/sessions/{room}");
    let token_call = |body: &str, who: &Identity| {
        codetether_api::postgres::livekit_token::handle(
            &request("POST", "/v1/livekit/token", body),
            who,
            Services {
                database: &database,
                opa: &opa,
                roles: &roles,
            },
            Some(&config),
        )
    };
    let token_body = format!(
        r#"{{"room_name":"{room}","identity":"voice-user","role":"admin","ttl_minutes":1440}}"#
    );
    let before = fixture.requests.lock().unwrap().len();
    assert_eq!(
        token_call(&token_body.replace("voice-user", "spoofed"), &owner).status,
        403
    );
    assert_eq!(
        token_call(&token_body.replace("1440", "1441"), &owner).status,
        422
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), before);
    let mut editor = identity("voice-a");
    editor.user.insert(
        "roles".into(),
        Value::Array(vec![Value::String("editor".into())]),
    );
    editor
        .user
        .insert("auth_source".into(), Value::String("api_key".into()));
    editor.user.insert(
        "api_key_scopes".into(),
        Value::Array(vec![Value::String("voice:write".into())]),
    );
    assert_eq!(token_call(&token_body, &editor).status, 403);
    assert_eq!(fixture.requests.lock().unwrap().len(), before);
    assert_eq!(token_call(&token_body, &identity("voice-b")).status, 404);
    let token_response = token_call(&token_body, &owner);
    assert_eq!(token_response.status, 200);
    let token_response = obj(std::str::from_utf8(&token_response.body).unwrap());
    assert_eq!(
        token_response["join_url"],
        Value::String("https://voice.example".into())
    );
    assert!(token_response.contains_key("access_token"));
    assert!(token_response.contains_key("expires_at"));
    let revoked = Identity {
        fail_at: 4,
        ..identity("voice-a")
    };
    assert_eq!(token_call(&token_body, &revoked).status, 403);

    let before = fixture.requests.lock().unwrap().len();
    assert_eq!(call("DELETE", &path, "", &identity("voice-b")).status, 404);
    assert_eq!(fixture.requests.lock().unwrap().len(), before + 1);
    let result = call("GET", &format!("{path}?user_id=spoofed"), "", &owner);
    assert_eq!(result.status, 200);
    let result = obj(std::str::from_utf8(&result.body).unwrap());
    assert_eq!(result["user_id"], Value::String("voice-user".into()));
    assert_eq!(result["created_at"], Value::from(100u64));
    assert!(result.contains_key("access_token"));
    assert_eq!(
        call("GET", &format!("{path}/state"), "", &owner).body,
        b"\"speaking\""
    );
    assert_eq!(call("DELETE", &path, "", &owner).status, 200);
    assert!(fixture.room.lock().unwrap().is_none());
    fixture.fail.store(true, Ordering::SeqCst);
    assert_eq!(call("POST", "/v1/voice/sessions", "{}", &owner).status, 503);
    assert!(fixture.room.lock().unwrap().is_none());
    fixture.fail.store(false, Ordering::SeqCst);
    let revoked = Identity {
        fail_at: 3,
        ..identity("voice-a")
    };
    let before = fixture.requests.lock().unwrap().len();
    assert_eq!(
        call("POST", "/v1/voice/sessions", "{}", &revoked).status,
        403
    );
    let requests = fixture.requests.lock().unwrap();
    assert_eq!(requests.len(), before + 1);
    assert!(requests.last().unwrap().0.ends_with("CreateRoom"));
    drop(requests);
    *fixture.room.lock().unwrap() = None;
    let media = |command: &str, who: &Identity| {
        codetether_api::postgres::mcp_media::invoke(
            &Object::from([("command".into(), Value::String(command.into()))]),
            who,
            Services {
                database: &database,
                opa: &opa,
                roles: &roles,
            },
            Some(&config),
        )
    };
    let before = fixture.requests.lock().unwrap().len();
    let created = media("create room TeamCall as spoofed", &owner).unwrap();
    assert_eq!(created["isError"], Value::Bool(false));
    let Value::Object(content) = &created["structuredContent"] else {
        panic!()
    };
    let Value::Object(message) = &content["message"] else {
        panic!()
    };
    let Value::Array(parts) = &message["parts"] else {
        panic!()
    };
    let Value::Object(part) = &parts[1] else {
        panic!()
    };
    let Value::Object(data) = &part["data"] else {
        panic!()
    };
    assert_eq!(
        data["participant_identity"],
        Value::String("voice-user".into())
    );
    assert_eq!(data["room_name"], Value::String("TeamCall".into()));
    assert!(data.contains_key("access_token"));
    let requests = fixture.requests.lock().unwrap();
    assert_eq!(requests.len(), before + 2);
    assert!(requests.last().unwrap().0.ends_with("CreateRoom"));
    drop(requests);
    let before = fixture.requests.lock().unwrap().len();
    assert_eq!(
        media("join room TeamCall as viewer", &owner).unwrap()["isError"],
        Value::Bool(false)
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), before + 1);
    assert_eq!(
        media("room info TeamCall", &owner).unwrap()["isError"],
        Value::Bool(false)
    );
    assert_eq!(
        media("join room TeamCall", &identity("voice-b")).unwrap()["isError"],
        Value::Bool(true)
    );
    let before = fixture.requests.lock().unwrap().len();
    assert_eq!(
        media("join room TeamCall as admin", &editor),
        Err(codetether_api::mcp::dispatch::HandlerError::Forbidden)
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), before);
    assert_eq!(
        media("list rooms", &owner).unwrap()["isError"],
        Value::Bool(false)
    );
    assert_eq!(
        media("help", &owner).unwrap()["isError"],
        Value::Bool(false)
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), before);
}
