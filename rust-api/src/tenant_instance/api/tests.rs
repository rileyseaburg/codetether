use super::*;
use crate::{json::Object, tenant_instance::Routing};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    time::Duration,
};
fn prepared() -> Vec<Prepared> {
    let Value::Object(pod) =
        json::parse(r#"{"containers":[{"name":"a2a-server","image":"example/api:test"}]}"#)
            .unwrap()
    else {
        panic!()
    };
    prepare(
        Scope {
            tenant: "t1",
            user: "u1",
            slug: "example",
        },
        Config {
            pod: &pod,
            domain: "example.test",
            port: 8000,
            routing: Routing::Gateway {
                name: "edge",
                namespace: "network",
                section: "https",
            },
        },
        Tier::Enterprise,
        "operation-1",
    )
    .unwrap()
}
fn confirmed(p: &Prepared) -> Value {
    let Value::Object(mut root) = p.body.clone() else {
        panic!()
    };
    let Some(Value::Object(mut meta)) = root.get("metadata").cloned() else {
        panic!()
    };
    meta.insert("uid".into(), Value::String("uid-1".into()));
    meta.insert("resourceVersion".into(), Value::String("123".into()));
    root.insert("metadata".into(), Value::Object(meta));
    Value::Object(root)
}
fn serve(method: &str, path: &str, status: u16, body: String, run: impl FnOnce(&LocalClient)) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
    let method = method.to_owned();
    let path = path.to_owned();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let request = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
        assert_eq!(request.method, method);
        assert_eq!(request.target, path);
        if method == "POST" {
            assert!(
                std::str::from_utf8(&request.body)
                    .unwrap()
                    .contains("operation-1")
            );
        }
        write!(
            stream,
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    run(&client);
    server.join().unwrap();
}
#[test]
fn create_and_inspect_all_resource_kinds() {
    for p in prepared() {
        let body = json::encode(&confirmed(&p));
        serve("POST", &p.collection, 201, body.clone(), |c| {
            assert_eq!(p.create(c, || true).unwrap().uid, "uid-1")
        });
        serve("GET", &p.path, 200, body, |c| {
            assert_eq!(
                p.lookup(c, || true).unwrap().unwrap().resource_version,
                "123"
            )
        });
    }
}
#[test]
fn rejects_foreign_ownership_and_unknown_write_receipts() {
    let p = prepared().remove(0);
    let body = json::encode(&confirmed(&p)).replace("operation-1", "operation-2");
    serve("GET", &p.path, 200, body.clone(), |c| {
        assert_eq!(p.lookup(c, || true), Err(Error::Conflict))
    });
    serve("POST", &p.collection, 201, body, |c| {
        assert_eq!(p.create(c, || true), Err(Error::OutcomeUnknown))
    });
    serve("POST", &p.collection, 409, "{}".into(), |c| {
        assert_eq!(p.create(c, || true), Err(Error::Conflict))
    });
    serve("POST", &p.collection, 503, "{}".into(), |c| {
        assert_eq!(p.create(c, || true), Err(Error::OutcomeUnknown))
    });
}
#[test]
fn absence_requires_matching_status_and_authorization_is_live() {
    let p = prepared().remove(0);
    serve("GET",&p.path,404,r#"{"kind":"Status","reason":"NotFound","details":{"name":"tenant-t1","kind":"namespaces"}}"#.into(),|c| assert_eq!(p.lookup(c,||true),Ok(None)));
    serve("GET", &p.path, 404, "{}".into(), |c| {
        assert_eq!(p.lookup(c, || true), Err(Error::Unavailable))
    });
    serve("GET", &p.path, 200, json::encode(&confirmed(&p)), |c| {
        let mut n = 0;
        assert_eq!(
            p.lookup(c, || {
                n += 1;
                n == 1
            }),
            Err(Error::Forbidden)
        );
    });
    serve(
        "POST",
        &p.collection,
        201,
        json::encode(&confirmed(&p)),
        |c| {
            let mut n = 0;
            assert_eq!(
                p.create(c, || {
                    n += 1;
                    n == 1
                }),
                Err(Error::OutcomeUnknown)
            );
        },
    );
    let c = LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(10)).unwrap();
    assert_eq!(p.create(&c, || false), Err(Error::Forbidden));
    assert_eq!(p.lookup(&c, || false), Err(Error::Forbidden));
}
#[test]
fn canonical_cpu_is_accepted_but_configuration_changes_are_not() {
    let p = prepared().remove(1);
    let actual = json::encode(&confirmed(&p));
    assert!(
        p.verify(&json::parse(&actual.replace("2000m", "2")).unwrap())
            .is_ok()
    );
    assert_eq!(
        p.verify(&json::parse(&actual.replace("2000m", "3")).unwrap()),
        Err(Error::Conflict)
    );
    assert_eq!(
        p.verify(&json::parse(&actual.replace("example/api:test", "other/api:test")).unwrap()),
        Err(Error::Conflict)
    );
    let a = Value::Array(vec![Value::Object(Object::new()), Value::Null]);
    assert!(!contains(
        &a,
        &Value::Array(vec![Value::Object(Object::new())]),
        &mut Vec::new()
    ));
}

#[test]
fn observations_are_owned_authorized_and_do_not_write() {
    use super::readiness::State;
    let resources = prepared();
    for index in [1, 3] {
        let p = &resources[index];
        let observe = |client: &LocalClient| {
            if index == 1 {
                p.rollout(client, || true)
            } else {
                p.route_acceptance(client, "example.test/controller", || true)
            }
        };
        serve("GET", &p.path, 200, json::encode(&confirmed(p)), |c| {
            let observed = observe(c).unwrap().unwrap();
            assert_eq!(observed.receipt.uid, "uid-1");
            assert_eq!(observed.state, State::Pending);
        });
        serve(
            "GET",
            &p.path,
            200,
            json::encode(&confirmed(p)).replace("operation-1", "foreign-op"),
            |c| {
                assert_eq!(observe(c), Err(Error::Conflict));
            },
        );
        let c =
            LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(10)).unwrap();
        if index == 1 {
            assert_eq!(p.rollout(&c, || false), Err(Error::Forbidden));
            assert_eq!(
                p.route_acceptance(&c, "example.test/controller", || true),
                Err(Error::Invalid)
            );
        } else {
            assert_eq!(
                p.route_acceptance(&c, "example.test/controller", || false),
                Err(Error::Forbidden)
            );
            assert_eq!(p.rollout(&c, || true), Err(Error::Invalid));
        }
    }
}

#[test]
fn explicit_service_account_has_owned_creation_without_rbac() {
    let scope = || Scope {
        tenant: "t1",
        user: "u1",
        slug: "org",
    };
    let account = ServiceAccount {
        name: "tenant-runtime".into(),
        automount_token: false,
    };
    let p = prepare_service_account(scope(), &account, "operation-1").unwrap();
    assert_eq!(
        p.path(),
        "/api/v1/namespaces/tenant-t1/serviceaccounts/tenant-runtime"
    );
    let Value::Object(body) = p.intent() else {
        panic!()
    };
    assert_eq!(
        body.get("automountServiceAccountToken"),
        Some(&Value::Bool(false))
    );
    assert!(!body.contains_key("secrets"));
    assert!(!body.contains_key("rules"));
    serve(
        "POST",
        &p.collection,
        201,
        json::encode(&confirmed(&p)),
        |c| assert_eq!(p.create(c, || true).unwrap().uid, "uid-1"),
    );
    serve(
        "GET",
        &p.path,
        200,
        json::encode(&confirmed(&p)).replace("operation-1", "different-op"),
        |c| assert_eq!(p.lookup(c, || true), Err(Error::Conflict)),
    );
    assert!(
        prepare_service_account(
            scope(),
            &ServiceAccount {
                name: "default".into(),
                automount_token: false
            },
            "op"
        )
        .is_err()
    );
    assert!(prepare_service_account(scope(), &account, "invalid/op").is_err());
}
