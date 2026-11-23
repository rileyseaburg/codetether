use super::*;
use crate::{
    json,
    knative_worker::{child, object},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn scope() -> Scope<'static> {
    Scope {
        namespace: "ns",
        session: "session-1",
        tenant: "tenant-1",
        workspace: "workspace-1",
    }
}
fn config() -> Config<'static> {
    Config {
        name: "workspace-claim",
        size: "20Gi",
        storage_class: Some("shared"),
        access_modes: &["ReadWriteMany"],
    }
}
fn current(scope: &Scope<'_>) -> String {
    let Value::Object(mut root) = manifest(scope, &config()).unwrap() else {
        panic!()
    };
    let mut meta = child(&root, "metadata").unwrap().clone();
    meta.insert("uid".into(), Value::String("pvc-uid".into()));
    meta.insert("resourceVersion".into(), Value::String("1".into()));
    root.insert("metadata".into(), Value::Object(meta));
    json::encode(&Value::Object(root))
}
fn server(responses: Vec<(u16, String)>, run: impl FnOnce(&LocalClient)) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let thread = std::thread::spawn(move || {
        for (status, body) in responses {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
            assert!(
                request
                    .target
                    .starts_with("/api/v1/namespaces/ns/persistentvolumeclaims")
            );
            assert!(matches!(request.method.as_str(), "GET" | "POST"));
            if request.method == "POST" {
                let value = json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap();
                assert_eq!(value, manifest(&scope(), &config()).unwrap());
            }
            write!(
                &stream,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    run(&client);
    thread.join().unwrap();
}
#[test]
fn creation_and_cross_session_reuse_preserve_workspace_volume() {
    server(vec![(404,r#"{"kind":"Status","reason":"NotFound","details":{"name":"workspace-claim","kind":"persistentvolumeclaims"}}"#.into()),(201,"{}".into()),(200,current(&scope()))],|client|{
        assert_eq!(ensure(client,&scope(),&config(),||true).unwrap(),Receipt{name:"workspace-claim".into(),uid:"pvc-uid".into()});
    });
    let next = Scope {
        session: "session-2",
        ..scope()
    };
    server(vec![(200, current(&scope()))], |client| {
        assert!(ensure(client, &next, &config(), || true).is_ok());
    });
    let foreign = Scope {
        tenant: "other",
        ..scope()
    };
    server(vec![(200, current(&foreign))], |client| {
        assert_eq!(
            ensure(client, &scope(), &config(), || true),
            Err(Error::Conflict)
        );
    });
}
#[test]
fn configuration_and_authorization_are_enforced() {
    let mut cfg = config();
    cfg.access_modes = &["ReadWriteOncePod", "ReadWriteMany"];
    assert!(matches!(manifest(&scope(), &cfg), Err(Error::Invalid)));
    cfg = config();
    cfg.name = "../escape";
    assert!(matches!(manifest(&scope(), &cfg), Err(Error::Invalid)));
    cfg = config();
    cfg.storage_class = Some("");
    let value = manifest(&scope(), &cfg).unwrap();
    assert_eq!(
        child(object(&value).unwrap(), "spec").unwrap()["storageClassName"],
        Value::String("".into())
    );
    cfg.storage_class = None;
    let value = manifest(&scope(), &cfg).unwrap();
    assert!(
        !child(object(&value).unwrap(), "spec")
            .unwrap()
            .contains_key("storageClassName")
    );
    server(vec![], |client| {
        assert_eq!(
            ensure(client, &scope(), &config(), || false),
            Err(Error::Forbidden)
        );
    });
}
