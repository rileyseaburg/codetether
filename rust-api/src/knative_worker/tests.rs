use super::*;
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn scope() -> Scope<'static> {
    Scope {
        namespace: "workers",
        session: "session-1",
        tenant: "tenant-1",
        workspace: "workspace-1",
    }
}
fn service(ready: &str, observed: u64) -> String {
    format!(
        r#"{{"apiVersion":"serving.knative.dev/v1","kind":"Service","metadata":{{"name":"codetether-session-session-1","namespace":"workers","uid":"uid-1","resourceVersion":"123","generation":2,"labels":{{"codetether.run/session":"session-1","codetether.run/tenant":"tenant-1","codetether.run/codebase":"workspace-1"}}}},"status":{{"observedGeneration":{observed},"conditions":[{{"type":"Ready","status":"{ready}"}}],"url":"https://worker.example.invalid"}}}}"#
    )
}
#[test]
fn ownership_and_generation_are_required() {
    for (condition, state) in [
        ("True", State::Ready),
        ("False", State::Failed),
        ("Unknown", State::Pending),
    ] {
        assert_eq!(
            observe(&scope(), &json::parse(&service(condition, 2)).unwrap())
                .unwrap()
                .state,
            state
        );
        assert_eq!(
            observe(&scope(), &json::parse(&service(condition, 1)).unwrap())
                .unwrap()
                .state,
            State::Pending
        );
    }
    for (from, to) in [
        ("tenant-1", "tenant-2"),
        ("workspace-1", "workspace-2"),
        ("session-1", "session-2"),
        ("workers", "elsewhere"),
    ] {
        assert_eq!(
            observe(
                &scope(),
                &json::parse(&service("True", 2).replace(from, to)).unwrap()
            ),
            Err(Error::Forbidden)
        );
    }
    assert_eq!(
        observe(&scope(), &json::parse(&service("bogus", 2)).unwrap()),
        Err(Error::Unavailable)
    );
    let mut invalid = scope();
    invalid.session = "../escape";
    assert_eq!(invalid.service_name(), Err(Error::Invalid));
}
#[test]
fn gateway_errors_are_not_absence_and_identity_is_rechecked() {
    for (status, allowed_after) in [
        (200, true),
        (404, true),
        (403, true),
        (500, true),
        (302, true),
        (200, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        let body = service("True", 2);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(
                request.target,
                "/apis/serving.knative.dev/v1/namespaces/workers/services/codetether-session-session-1"
            );
            write!(
                &stream,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut calls = 0;
        let result = lookup(&client, &scope(), || {
            calls += 1;
            calls == 1 || allowed_after
        });
        assert_eq!(calls, 2);
        if !allowed_after {
            assert_eq!(result, Err(Error::Forbidden));
        } else {
            match status {
                200 => assert_eq!(result.unwrap().unwrap().state, State::Ready),
                404 => assert_eq!(result, Ok(None)),
                _ => assert_eq!(result, Err(Error::Unavailable)),
            }
        }
        server.join().unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
    assert_eq!(lookup(&client, &scope(), || false), Err(Error::Forbidden));
    assert!(listener.accept().is_err());
}

#[test]
fn malformed_conditions_and_missing_resource_identity_fail_closed() {
    let original = json::parse(&service("True", 2)).unwrap();
    let Value::Object(mut root) = original else {
        panic!()
    };
    root.remove("status");
    assert_eq!(
        observe(&scope(), &Value::Object(root.clone()))
            .unwrap()
            .state,
        State::Creating
    );
    let Value::Object(mut metadata) = root["metadata"].clone() else {
        panic!()
    };
    metadata.remove("uid");
    root.insert("metadata".into(), Value::Object(metadata));
    assert_eq!(
        observe(&scope(), &Value::Object(root)),
        Err(Error::Unavailable)
    );
    let duplicate = service("True", 2).replace(
        r#"{"type":"Ready","status":"True"}"#,
        r#"{"type":"Ready","status":"True"},{"type":"Ready","status":"False"}"#,
    );
    assert_eq!(
        observe(&scope(), &json::parse(&duplicate).unwrap()),
        Err(Error::Unavailable)
    );
    let no_observation = service("True", 2).replace("\"observedGeneration\":2,", "");
    assert_eq!(
        observe(&scope(), &json::parse(&no_observation).unwrap())
            .unwrap()
            .state,
        State::Pending
    );
}
