use super::*;
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn rendered() -> Rendered {
    Rendered {
        service:json::parse(r#"{"apiVersion":"serving.knative.dev/v1","kind":"Service","metadata":{"name":"codetether-session-s1","namespace":"ns","labels":{"codetether.run/session":"s1","codetether.run/tenant":"t1","codetether.run/codebase":"w1"}},"spec":{"template":{"spec":{"containers":[{"image":"worker:test"}]}}}}"#).unwrap(),
        trigger:json::parse(r#"{"apiVersion":"eventing.knative.dev/v1","kind":"Trigger","metadata":{"name":"trigger-session-s1","namespace":"ns","labels":{"codetether.run/session":"s1","codetether.run/tenant":"t1"}},"spec":{"broker":"task-broker","filter":{"attributes":{"type":"codetether.task.created","session":"s1","tenant":"t1"}},"subscriber":{"ref":{"apiVersion":"serving.knative.dev/v1","kind":"Service","name":"codetether-session-s1"},"uri":"/task"}}}"#).unwrap(),
    }
}
fn scope() -> Scope<'static> {
    Scope {
        namespace: "ns",
        session: "s1",
        tenant: "t1",
        workspace: "w1",
    }
}
fn existing(value: &Value, op: &str) -> String {
    let Value::Object(mut root) = owned(value, op).unwrap() else {
        panic!()
    };
    let mut metadata = child(&root, "metadata").unwrap().clone();
    metadata.insert("uid".into(), Value::String("object-uid".into()));
    metadata.insert("resourceVersion".into(), Value::String("42".into()));
    root.insert("metadata".into(), Value::Object(metadata));
    json::encode(&Value::Object(root))
}
struct Step {
    method: &'static str,
    path: String,
    status: u16,
    body: String,
}
fn get(path: &str, status: u16, body: String) -> Step {
    Step {
        method: "GET",
        path: path.into(),
        status,
        body,
    }
}
fn post(path: &str, status: u16) -> Step {
    Step {
        method: "POST",
        path: path.into(),
        status,
        body: "{}".into(),
    }
}
fn missing(name: &str, kind: &str) -> String {
    format!(
        r#"{{"kind":"Status","reason":"NotFound","details":{{"name":"{name}","kind":"{kind}"}}}}"#
    )
}
fn serve(steps: Vec<Step>, run: impl FnOnce(&LocalClient)) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let server = std::thread::spawn(move || {
        for step in steps {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
            assert_eq!(request.method, step.method);
            assert_eq!(request.target, step.path);
            if step.method == "POST" {
                let value = json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap();
                let annotations = child(
                    child(object(&value).unwrap(), "metadata").unwrap(),
                    "annotations",
                )
                .unwrap();
                assert_eq!(string(annotations, OPERATION).unwrap(), "operation-1");
            }
            write!(
                &stream,
                "HTTP/1.1 {} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                step.status,
                step.body.len(),
                step.body
            )
            .unwrap();
        }
    });
    run(&client);
    server.join().unwrap();
}
const SERVICES: &str = "/apis/serving.knative.dev/v1/namespaces/ns/services";
const SERVICE: &str = "/apis/serving.knative.dev/v1/namespaces/ns/services/codetether-session-s1";
const TRIGGERS: &str = "/apis/eventing.knative.dev/v1/namespaces/ns/triggers";
const TRIGGER: &str = "/apis/eventing.knative.dev/v1/namespaces/ns/triggers/trigger-session-s1";
#[test]
fn creates_reads_back_and_replays_only_owned_resources() {
    let r = rendered();
    serve(
        vec![
            get(SERVICE, 404, missing("codetether-session-s1", "services")),
            post(SERVICES, 201),
            get(SERVICE, 200, existing(&r.service, "operation-1")),
            get(TRIGGER, 404, missing("trigger-session-s1", "triggers")),
            post(TRIGGERS, 201),
            get(TRIGGER, 200, existing(&r.trigger, "operation-1")),
        ],
        |client| {
            assert_eq!(
                ensure(client, &scope(), &r, "operation-1", || true),
                Ok(Receipt {
                    service_uid: "object-uid".into(),
                    trigger_uid: "object-uid".into()
                })
            );
        },
    );
    serve(
        vec![
            get(SERVICE, 200, existing(&r.service, "operation-1")),
            get(TRIGGER, 200, existing(&r.trigger, "operation-1")),
        ],
        |client| {
            assert!(ensure(client, &scope(), &r, "operation-1", || true).is_ok());
        },
    );
    serve(
        vec![get(
            SERVICE,
            200,
            existing(&r.service, "some-other-operation"),
        )],
        |client| {
            assert_eq!(
                ensure(client, &scope(), &r, "operation-1", || true),
                Err(Error::Conflict)
            );
        },
    );
}
#[test]
fn partial_failure_and_post_conflicts_are_not_automatic_deletions() {
    let r = rendered();
    serve(
        vec![
            get(SERVICE, 404, missing("codetether-session-s1", "services")),
            post(SERVICES, 409),
            get(SERVICE, 200, existing(&r.service, "operation-1")),
            get(TRIGGER, 500, "{}".into()),
        ],
        |client| {
            assert_eq!(
                ensure(client, &scope(), &r, "operation-1", || true),
                Err(Error::OutcomeUnknown)
            );
        },
    );
    serve(
        vec![
            get(SERVICE, 404, missing("codetether-session-s1", "services")),
            post(SERVICES, 503),
        ],
        |client| {
            assert_eq!(
                ensure(client, &scope(), &r, "operation-1", || true),
                Err(Error::OutcomeUnknown)
            );
        },
    );
    serve(vec![get(SERVICE, 404, "{}".into())], |client| {
        assert_eq!(
            ensure(client, &scope(), &r, "operation-1", || true),
            Err(Error::Unavailable)
        );
    });
}
#[test]
fn authorization_and_payload_ownership_are_checked_before_write() {
    let r = rendered();
    serve(
        vec![get(
            SERVICE,
            404,
            missing("codetether-session-s1", "services"),
        )],
        |client| {
            let mut n = 0;
            assert_eq!(
                ensure(client, &scope(), &r, "operation-1", || {
                    n += 1;
                    n < 3
                }),
                Err(Error::Forbidden)
            );
        },
    );
    serve(vec![], |client| {
        assert_eq!(
            ensure(client, &scope(), &r, "operation-1", || false),
            Err(Error::Forbidden)
        );
    });
    let mut invalid = rendered();
    invalid.service = json::parse(&json::encode(&r.service).replace("t1", "other-tenant")).unwrap();
    serve(vec![], |client| {
        assert_eq!(
            ensure(client, &scope(), &invalid, "operation-1", || true),
            Err(Error::Invalid)
        );
    });
    let mut drift = json::parse(&existing(&r.service, "operation-1")).unwrap();
    if let Value::Object(root) = &mut drift {
        root.insert(
            "spec".into(),
            json::parse(r#"{"template":{"spec":{"containers":[{"image":"wrong"}]}}}"#).unwrap(),
        );
    }
    assert_eq!(
        verify(&drift, &owned(&r.service, "operation-1").unwrap()),
        Err(Error::Conflict)
    );
}

#[test]
fn session_ownership_is_stable_and_tenant_scoped() {
    assert_eq!(
        session_operation(&scope()).unwrap(),
        session_operation(&scope()).unwrap()
    );
    let other = Scope {
        tenant: "other",
        ..scope()
    };
    assert_ne!(
        session_operation(&scope()).unwrap(),
        session_operation(&other).unwrap()
    );
    let other = Scope {
        workspace: "other",
        ..scope()
    };
    assert_ne!(
        session_operation(&scope()).unwrap(),
        session_operation(&other).unwrap()
    );
}
