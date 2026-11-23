use codetether_api::{
    http,
    json::{self, Object, Value},
    task_jobs::kubernetes::{Client, Error, Scope},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
const ROOT: &str = "/apis/batch/v1/namespaces/test/jobs";
fn scope() -> Scope<'static> {
    Scope {
        name: "ct-task-test",
        task: "task",
        workspace: "workspace",
    }
}
fn job() -> Object {
    let Value::Object(job)=json::parse(r#"{"apiVersion":"batch/v1","kind":"Job","metadata":{"name":"ct-task-test","namespace":"test","uid":"uid-1","resourceVersion":"7","labels":{"codetether.io/task-job":"true"},"annotations":{"codetether.io/task-id":"task","codetether.io/workspace-id":"workspace"}},"spec":{"backoffLimit":0,"template":{"spec":{"restartPolicy":"Never"}}}}"#).unwrap() else{panic!()};
    job
}
fn manifest() -> Object {
    let mut job = job();
    let Some(Value::Object(mut meta)) = job.remove("metadata") else {
        panic!()
    };
    for key in ["namespace", "uid", "resourceVersion"] {
        meta.remove(key);
    }
    job.insert("metadata".into(), Value::Object(meta));
    job
}
fn encoded(job: Object) -> String {
    json::encode(&Value::Object(job))
}
fn page(version: &str, next: &str, jobs: Vec<Object>) -> String {
    encoded(Object::from([
        ("apiVersion".into(), Value::String("batch/v1".into())),
        ("kind".into(), Value::String("JobList".into())),
        (
            "metadata".into(),
            Value::Object(Object::from([
                ("resourceVersion".into(), Value::String(version.into())),
                ("continue".into(), Value::String(next.into())),
            ])),
        ),
        (
            "items".into(),
            Value::Array(jobs.into_iter().map(Value::Object).collect()),
        ),
    ]))
}
struct Reply {
    method: &'static str,
    path: String,
    status: u16,
    body: String,
}
fn reply(
    method: &'static str,
    path: impl Into<String>,
    status: u16,
    body: impl Into<String>,
) -> Reply {
    Reply {
        method,
        path: path.into(),
        status,
        body: body.into(),
    }
}
fn server(replies: Vec<Reply>) -> (Client, thread::JoinHandle<Vec<http::Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "test").unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for response in replies {
            let deadline = Instant::now() + Duration::from_secs(5);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing {}", response.path);
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, response.method);
            assert_eq!(request.target, response.path);
            assert_eq!(
                request.header_values("authorization").collect::<Vec<_>>(),
                vec![b"Bearer synthetic".as_slice()]
            );
            requests.push(request);
            if response.status != 0 {
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {} Reply\r\nContent-Length: {}\r\n\r\n{}",
                    response.status,
                    response.body.len(),
                    response.body
                )
                .unwrap();
            }
        }
        requests
    });
    (client, handle)
}
fn listing() -> String {
    format!("{ROOT}?labelSelector=codetether.io%2Ftask-job%3Dtrue&limit=100")
}
#[test]
fn pages_a_consistent_collection_and_percent_encodes_the_token() {
    let (client, server) = server(vec![
        reply("GET", listing(), 200, page("10", "next/+?", vec![job()])),
        reply(
            "GET",
            format!("{}&continue=next%2F%2B%3F", listing()),
            200,
            page("10", "", vec![]),
        ),
    ]);
    let mut checks = 0;
    assert_eq!(
        client
            .list(|| {
                checks += 1;
                true
            })
            .unwrap(),
        vec![job()]
    );
    assert_eq!(checks, 4);
    server.join().unwrap();
}
#[test]
fn rejects_expired_changed_duplicate_or_incomplete_collections() {
    for (status, body) in [
        (410, "{}".into()),
        (200, page("11", "", vec![])),
        (200, page("10", "", vec![job()])),
        (200, page("10", "next", vec![])),
    ] {
        let (client, server) = server(vec![
            reply("GET", listing(), 200, page("10", "next", vec![job()])),
            reply("GET", format!("{}&continue=next", listing()), status, body),
        ]);
        assert_eq!(client.list(|| true), Err(Error::Unavailable));
        server.join().unwrap();
    }
    let bad = page("10", "", vec![]).replace(
        r#""continue":"""#,
        r#""continue":"","remainingItemCount":2"#,
    );
    let (client, server) = server(vec![reply("GET", listing(), 200, bad)]);
    assert_eq!(client.list(|| true), Err(Error::Unavailable));
    server.join().unwrap();
}
#[test]
fn checks_lookup_ownership_and_authority_after_the_response() {
    let foreign = encoded(job()).replace(
        r#""codetether.io/workspace-id":"workspace""#,
        r#""codetether.io/workspace-id":"other""#,
    );
    let (client, server) = server(vec![reply(
        "GET",
        format!("{ROOT}/ct-task-test"),
        200,
        foreign,
    )]);
    assert_eq!(client.lookup(&scope(), || true), Err(Error::Binding));
    server.join().unwrap();
    let (client, server) = self::server(vec![reply(
        "GET",
        format!("{ROOT}/ct-task-test"),
        200,
        encoded(job()),
    )]);
    let mut checks = 0;
    assert_eq!(
        client.lookup(&scope(), || {
            checks += 1;
            checks == 1
        }),
        Err(Error::Forbidden)
    );
    server.join().unwrap();
    let (client, server) = self::server(vec![reply(
        "GET",
        format!("{ROOT}/ct-task-test"),
        404,
        "{}",
    )]);
    assert_eq!(client.lookup(&scope(), || true), Ok(None));
    server.join().unwrap();
}
#[test]
fn creates_once_and_confirms_the_same_uid_and_requested_spec() {
    let (client, server) = server(vec![
        reply("POST", ROOT, 201, encoded(job())),
        reply("GET", format!("{ROOT}/ct-task-test"), 200, encoded(job())),
    ]);
    assert_eq!(
        client.create(&scope(), &manifest(), || true).unwrap(),
        job()
    );
    let requests = server.join().unwrap();
    let expected = encoded(manifest());
    let Value::Object(mut sent) =
        json::parse(std::str::from_utf8(&requests[0].body).unwrap()).unwrap()
    else {
        panic!()
    };
    let Some(Value::Object(mut meta)) = sent.remove("metadata") else {
        panic!()
    };
    assert_eq!(meta.remove("namespace"), Some(Value::String("test".into())));
    sent.insert("metadata".into(), Value::Object(meta));
    assert_eq!(encoded(sent), expected);
}
#[test]
fn uncertain_creation_never_repeats_the_post() {
    for status in [0, 409, 500] {
        let (client, server) = server(vec![reply("POST", ROOT, status, "{}")]);
        assert_eq!(
            client.create(&scope(), &manifest(), || true),
            Err(Error::OutcomeUnknown)
        );
        assert_eq!(server.join().unwrap().len(), 1);
    }
    for changed in [
        encoded(job()).replace("uid-1", "uid-2"),
        encoded(job()).replace(r#""backoffLimit":0"#, r#""backoffLimit":6"#),
    ] {
        let (client, server) = server(vec![
            reply("POST", ROOT, 201, encoded(job())),
            reply("GET", format!("{ROOT}/ct-task-test"), 200, changed),
        ]);
        assert_eq!(
            client.create(&scope(), &manifest(), || true),
            Err(Error::OutcomeUnknown)
        );
        server.join().unwrap();
    }
    let (client, server) = server(vec![reply("POST", ROOT, 201, encoded(job()))]);
    let mut checks = 0;
    assert_eq!(
        client.create(&scope(), &manifest(), || {
            checks += 1;
            checks == 1
        }),
        Err(Error::OutcomeUnknown)
    );
    assert_eq!(server.join().unwrap().len(), 1);
}
#[test]
fn template_is_scoped_and_pre_authorization_does_not_contact_the_gateway() {
    let cm = encoded(Object::from([
        ("apiVersion".into(), Value::String("v1".into())),
        ("kind".into(), Value::String("ConfigMap".into())),
        (
            "metadata".into(),
            Value::Object(Object::from([
                ("name".into(), Value::String("template".into())),
                ("namespace".into(), Value::String("test".into())),
            ])),
        ),
        (
            "data".into(),
            Value::Object(Object::from([(
                "job.json".into(),
                Value::String(encoded(manifest())),
            )])),
        ),
    ]));
    let (client, server) = server(vec![reply(
        "GET",
        "/api/v1/namespaces/test/configmaps/template",
        200,
        cm,
    )]);
    assert_eq!(client.template("template", || true).unwrap(), manifest());
    server.join().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "test").unwrap();
    assert_eq!(client.list(|| false), Err(Error::Forbidden));
    assert_eq!(
        client.create(&scope(), &manifest(), || false),
        Err(Error::Forbidden)
    );
    assert!(listener.accept().is_err());
}
