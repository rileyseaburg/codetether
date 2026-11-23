use super::*;
use crate::json::Object;
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn fixture() -> Value {
    let service = r#"{"apiVersion":"serving.knative.dev/v1","kind":"Service","metadata":{"name":"codetether-session-SESSION_ID","namespace":"ns","labels":{"codetether.run/session":"SESSION_ID","codetether.run/tenant":"TENANT_ID","codetether.run/codebase":"CODEBASE_ID"}},"spec":{"template":{"spec":{"containers":[{"image":"worker:test"}]}}}}"#;
    let trigger = r#"{"apiVersion":"eventing.knative.dev/v1","kind":"Trigger","metadata":{"name":"trigger-session-SESSION_ID","namespace":"ns","labels":{"codetether.run/session":"SESSION_ID","codetether.run/tenant":"TENANT_ID"}},"spec":{"broker":"tasks","filter":{"attributes":{"type":"codetether.task.created","session":"SESSION_ID","tenant":"TENANT_ID"}},"subscriber":{"ref":{"apiVersion":"serving.knative.dev/v1","kind":"Service","name":"codetether-session-SESSION_ID"},"uri":"/task"}}}"#;
    let Value::Object(mut root)=json::parse(r#"{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"worker-template","namespace":"ns","uid":"uid-1","resourceVersion":"42"}}"#).unwrap() else{panic!()};
    root.insert(
        "data".into(),
        Value::Object(Object::from([
            (
                "service-template.json".into(),
                Value::String(service.into()),
            ),
            (
                "trigger-template.json".into(),
                Value::String(trigger.into()),
            ),
        ])),
    );
    Value::Object(root)
}
#[test]
fn snapshot_retains_identity_and_renders_only_its_namespace() {
    let snap = inspect("ns", "worker-template", &fixture()).unwrap();
    assert_eq!(snap.uid, "uid-1");
    assert_eq!(snap.resource_version, "42");
    let mut scope = Scope {
        namespace: "ns",
        session: "s1",
        tenant: "t1",
        workspace: "w1",
    };
    let workspace = Workspace {
        mount_path: "/workspace",
        base_path: "/workspace/repos",
        pvc_name: None,
    };
    let rendered = snap.render(&scope, &workspace).unwrap();
    assert_eq!(
        string(
            child(object(&rendered.service).unwrap(), "metadata").unwrap(),
            "name"
        ),
        Ok("codetether-session-s1")
    );
    scope.namespace = "other";
    assert!(matches!(
        snap.render(&scope, &workspace),
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        inspect("other", "worker-template", &fixture()),
        Err(Error::Forbidden)
    ));
    let value = json::parse(
        &json::encode(&fixture()).replace("service-template.json", "service-template.yaml"),
    )
    .unwrap();
    assert!(matches!(
        inspect("ns", "worker-template", &value),
        Err(Error::Unavailable)
    ));
}
#[test]
fn gateway_read_rechecks_access_and_has_no_failure_fallback() {
    for (status, allow) in [
        (200, true),
        (200, false),
        (404, true),
        (403, true),
        (500, true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        let body = json::encode(&fixture());
        let thread = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(
                request.target,
                "/api/v1/namespaces/ns/configmaps/worker-template"
            );
            write!(
                &stream,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut calls = 0;
        let result = load(&client, "ns", "worker-template", || {
            calls += 1;
            calls == 1 || allow
        });
        if !allow {
            assert!(matches!(result, Err(Error::Forbidden)));
        } else if status == 200 {
            assert_eq!(result.unwrap().resource_version, "42");
        } else {
            assert!(matches!(result, Err(Error::Unavailable)));
        }
        assert_eq!(calls, 2);
        thread.join().unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
    assert!(matches!(
        load(&client, "ns", "../escape", || true),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        load(&client, "ns", "worker-template", || false),
        Err(Error::Forbidden)
    ));
    assert!(listener.accept().is_err());
}

#[test]
fn malformed_or_deleting_configmaps_are_rejected() {
    for template in ["[]", "null", "{invalid", ""] {
        let Value::Object(mut value) = fixture() else {
            panic!()
        };
        let mut data = child(&value, "data").unwrap().clone();
        data.insert(
            "service-template.json".into(),
            Value::String(template.into()),
        );
        value.insert("data".into(), Value::Object(data));
        assert!(matches!(
            inspect("ns", "worker-template", &Value::Object(value)),
            Err(Error::Invalid)
        ));
    }
    let Value::Object(mut value) = fixture() else {
        panic!()
    };
    let mut metadata = child(&value, "metadata").unwrap().clone();
    metadata.insert(
        "deletionTimestamp".into(),
        Value::String("2026-11-23T12:00:00Z".into()),
    );
    value.insert("metadata".into(), Value::Object(metadata));
    assert!(matches!(
        inspect("ns", "worker-template", &Value::Object(value)),
        Err(Error::Forbidden)
    ));
}
