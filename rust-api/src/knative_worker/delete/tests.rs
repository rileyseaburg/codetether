use super::*;
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn scope() -> Scope<'static> {
    Scope {
        namespace: "workers",
        session: "s1",
        tenant: "t1",
        workspace: "w1",
    }
}
fn document(tenant: &str, uid: &str, deleting: bool) -> String {
    format!(
        r#"{{"apiVersion":"serving.knative.dev/v1","kind":"Service","metadata":{{"name":"codetether-session-s1","namespace":"workers","uid":"{uid}","resourceVersion":"42","labels":{{"codetether.run/session":"s1","codetether.run/tenant":"{tenant}","codetether.run/codebase":"w1"}}{}}}}}"#,
        if deleting {
            r#", "deletionTimestamp":"2026-11-23T00:00:00Z""#
        } else {
            ""
        }
    )
}
fn absent() -> String {
    r#"{"kind":"Status","reason":"NotFound","details":{"name":"codetether-session-s1"}}"#.into()
}
fn run(
    steps: Vec<(&'static str, u16, String)>,
    authorize: impl FnMut() -> bool,
) -> Result<State, Error> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let server = std::thread::spawn(move || {
        for (method, status, body) in steps {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
            assert_eq!(request.method, method);
            assert_eq!(
                request.target,
                "/apis/serving.knative.dev/v1/namespaces/workers/services/codetether-session-s1"
            );
            if method == "DELETE" {
                let Value::Object(value) =
                    json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                else {
                    panic!()
                };
                assert_eq!(
                    value["propagationPolicy"],
                    Value::String("Foreground".into())
                );
                assert_eq!(
                    value["preconditions"],
                    Value::Object(Object::from([
                        ("uid".into(), Value::String("u1".into())),
                        ("resourceVersion".into(), Value::String("42".into()))
                    ]))
                );
            }
            if status != 0 {
                write!(stream,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        }
    });
    let result = remove(&client, &scope(), Resource::Service, "u1", authorize);
    server.join().unwrap();
    result
}
#[test]
fn pinned_deletion_requires_confirmed_absence() {
    assert_eq!(
        run(
            vec![
                ("GET", 200, document("t1", "u1", false)),
                ("DELETE", 202, "{}".into()),
                ("GET", 404, absent())
            ],
            || true
        ),
        Ok(State::Absent)
    );
    assert_eq!(
        run(
            vec![
                ("GET", 200, document("t1", "u1", false)),
                ("DELETE", 200, "{}".into()),
                ("GET", 200, document("t1", "u1", true))
            ],
            || true
        ),
        Ok(State::Pending)
    );
    assert_eq!(
        run(vec![("GET", 200, document("t1", "u1", true))], || true),
        Ok(State::Pending)
    );
    assert_eq!(
        run(vec![("GET", 404, absent())], || true),
        Ok(State::Absent)
    );
}
#[test]
fn foreign_or_replaced_resources_and_gateway_errors_are_not_deleted() {
    assert_eq!(
        run(vec![("GET", 200, document("t2", "u1", false))], || true),
        Err(Error::Forbidden)
    );
    assert_eq!(
        run(vec![("GET", 200, document("t1", "u2", false))], || true),
        Err(Error::Conflict)
    );
    assert_eq!(
        run(vec![("GET", 404, "{}".into())], || true),
        Err(Error::Unavailable)
    );
    let mut calls = 0;
    assert_eq!(
        run(vec![("GET", 200, document("t1", "u1", false))], || {
            calls += 1;
            calls == 1
        }),
        Err(Error::Forbidden)
    );
}
#[test]
fn post_write_uncertainty_is_preserved_without_retry() {
    assert_eq!(
        run(
            vec![
                ("GET", 200, document("t1", "u1", false)),
                ("DELETE", 0, String::new())
            ],
            || true
        ),
        Err(Error::OutcomeUnknown)
    );
    assert_eq!(
        run(
            vec![
                ("GET", 200, document("t1", "u1", false)),
                ("DELETE", 409, "{}".into())
            ],
            || true
        ),
        Err(Error::Conflict)
    );
    assert_eq!(
        run(
            vec![
                ("GET", 200, document("t1", "u1", false)),
                ("DELETE", 200, "{}".into()),
                ("GET", 200, document("t1", "u2", false))
            ],
            || true
        ),
        Err(Error::OutcomeUnknown)
    );
}
#[test]
fn trigger_uses_existing_resource_contract() {
    let (path, version, name, kind) = Resource::Trigger.identity(&scope()).unwrap();
    assert_eq!(
        path,
        "/apis/eventing.knative.dev/v1/namespaces/workers/triggers/trigger-session-s1"
    );
    assert_eq!(version, "eventing.knative.dev/v1");
    assert_eq!(name, "trigger-session-s1");
    assert_eq!(kind, "Trigger");
}
