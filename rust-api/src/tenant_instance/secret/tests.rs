use super::*;
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn plan() -> Plan {
    Plan::new(
        Source {
            namespace: "operators",
            name: "registry",
            uid: "source-uid",
            resource_version: "42",
            kind: Kind::DockerConfigJson,
        },
        Scope {
            tenant: "t1",
            user: "u1",
            slug: "org",
        },
        "pull-secret",
        "op1",
    )
    .unwrap()
}
fn source() -> String {
    r#"{"apiVersion":"v1","kind":"Secret","metadata":{"namespace":"operators","name":"registry","uid":"source-uid","resourceVersion":"42"},"type":"kubernetes.io/dockerconfigjson","data":{".dockerconfigjson":"e30="}}"#.into()
}
fn target(plan: &Plan) -> String {
    let Value::Object(mut meta) = plan.metadata.clone() else {
        panic!()
    };
    meta.insert("uid".into(), string("target-uid"));
    meta.insert("resourceVersion".into(), string("7"));
    json::encode(&object([
        ("apiVersion", string("v1")),
        ("kind", string("Secret")),
        ("metadata", Value::Object(meta)),
        ("type", string("kubernetes.io/dockerconfigjson")),
        ("immutable", Value::Bool(true)),
        ("data", object([(".dockerconfigjson", string("e30="))])),
    ]))
}
fn serve(steps: Vec<(&str, String, u16, String)>, run: impl FnOnce(&LocalClient)) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let steps = steps
        .into_iter()
        .map(|(m, p, s, b)| (m.to_owned(), p, s, b))
        .collect::<Vec<_>>();
    let thread = std::thread::spawn(move || {
        for (method, path, status, body) in steps {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let req = crate::http::read_request(&mut BufReader::new(&mut stream)).unwrap();
            assert_eq!(req.method, method);
            assert_eq!(req.target, path);
            if method == "POST" {
                let request = parse(&req.body).unwrap();
                assert_eq!(
                    map(&request).unwrap().get("immutable"),
                    Some(&Value::Bool(true))
                );
            }
            write!(
                stream,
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
fn copies_only_pinned_data_and_inspects_owned_target() {
    let p = plan();
    let intent = json::encode(&p.intent());
    assert!(!intent.contains("e30="));
    assert!(!intent.contains("data"));
    for method in ["POST", "GET"] {
        serve(
            vec![
                ("GET", p.source_path.clone(), 200, source()),
                (
                    method,
                    if method == "POST" {
                        p.collection.clone()
                    } else {
                        p.target_path.clone()
                    },
                    if method == "POST" { 201 } else { 200 },
                    target(&p),
                ),
            ],
            |c| {
                let receipt = if method == "POST" {
                    p.create(c, || true).unwrap()
                } else {
                    p.inspect(c, || true).unwrap().unwrap()
                };
                assert_eq!(receipt.uid, "target-uid");
            },
        );
    }
}
#[test]
fn source_rotation_or_wrong_type_never_writes() {
    let p = plan();
    for body in [
        source().replace("\"42\"", "\"43\""),
        source().replace("source-uid", "other-uid"),
        source().replace(
            "kubernetes.io/dockerconfigjson",
            "kubernetes.io/service-account-token",
        ),
        source().replace("e30=", "e31="),
    ] {
        serve(vec![("GET", p.source_path.clone(), 200, body)], |c| {
            assert_eq!(p.create(c, || true), Err(Error::Conflict))
        });
    }
}
#[test]
fn rejects_foreign_target_and_ambiguous_write_receipt() {
    let p = plan();
    serve(
        vec![
            ("GET", p.source_path.clone(), 200, source()),
            (
                "GET",
                p.target_path.clone(),
                200,
                target(&p).replace("op1", "other-op"),
            ),
        ],
        |c| assert_eq!(p.inspect(c, || true), Err(Error::Conflict)),
    );
    serve(
        vec![
            ("GET", p.source_path.clone(), 200, source()),
            ("POST", p.collection.clone(), 201, "{}".into()),
        ],
        |c| assert_eq!(p.create(c, || true), Err(Error::OutcomeUnknown)),
    );
}
#[test]
fn revocation_after_source_read_stops_copy() {
    let p = plan();
    serve(vec![("GET", p.source_path.clone(), 200, source())], |c| {
        let mut calls = 0;
        assert_eq!(
            p.create(c, || {
                calls += 1;
                calls == 1
            }),
            Err(Error::Forbidden)
        );
    });
}

#[test]
fn target_absence_requires_exact_receipt_and_extra_credentials_conflict() {
    let p = plan();
    serve(vec![("GET",p.source_path.clone(),200,source()),("GET",p.target_path.clone(),404,r#"{"kind":"Status","reason":"NotFound","details":{"kind":"secrets","name":"pull-secret"}}"#.into())],|c|assert_eq!(p.inspect(c,||true),Ok(None)));
    serve(
        vec![
            ("GET", p.source_path.clone(), 200, source()),
            ("GET", p.target_path.clone(), 404, "{}".into()),
        ],
        |c| assert_eq!(p.inspect(c, || true), Err(Error::Unavailable)),
    );
    let extra = target(&p).replace(
        r#"".dockerconfigjson":"e30=""#,
        r#"".dockerconfigjson":"e30=","unexpected":"e30=""#,
    );
    serve(
        vec![
            ("GET", p.source_path.clone(), 200, source()),
            ("GET", p.target_path.clone(), 200, extra),
        ],
        |c| assert_eq!(p.inspect(c, || true), Err(Error::Conflict)),
    );
}
#[test]
fn permission_loss_after_creation_is_uncertain() {
    let p = plan();
    serve(
        vec![
            ("GET", p.source_path.clone(), 200, source()),
            ("POST", p.collection.clone(), 201, target(&p)),
        ],
        |c| {
            let mut calls = 0;
            assert_eq!(
                p.create(c, || {
                    calls += 1;
                    calls < 4
                }),
                Err(Error::OutcomeUnknown)
            );
        },
    );
}
