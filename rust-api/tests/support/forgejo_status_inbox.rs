use super::{Database, Duration};
use codetether_api::{
    forgejo::status_event,
    github::mention::Mentions,
    http::{Header, Request},
    postgres::{
        execution_claim::Error, forgejo_issue_inbox::Binding, forgejo_status_inbox::accept, usage,
    },
};
fn event(description: &str) -> status_event::Event {
    let body = format!(
        r#"{{"state":"failure","sha":"0123456789012345678901234567890123456789","context":"ci/test","description":"{description}","repository":{{"full_name":"owner/repo","token":"do-not-store"}},"sender":{{"login":"ci"}}}}"#
    );
    // Independent HMAC-SHA256 fixture values (Node crypto), not the parser's signer.
    let signature = match description {
        "failed" => "e1c0cf8ceb1b1e5ca4b7762919b39fc8432db290f8be936a0c31810ab729cfb7",
        "another failure" => "fdf3bfecd58a15a02a21483ea7cfb4c59d000f7a663ee3d9e9b35ebc440be5a7",
        _ => panic!("unsigned fixture"),
    };
    status_event::verify(
        &Request {
            method: "POST".into(),
            target: "/v1/webhooks/forgejo".into(),
            headers: vec![
                Header {
                    name: "X-Forgejo-Event".into(),
                    value: b"status".to_vec(),
                },
                Header {
                    name: "X-Forgejo-Signature".into(),
                    value: signature.as_bytes().to_vec(),
                },
            ],
            trailers: vec![],
            body: body.into_bytes(),
        },
        b"secret",
        &Mentions::new("codetether", ""),
    )
    .unwrap()
    .unwrap()
}
#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn status_receipts_require_opt_in_authority_and_immutable_routing() {
    let db = Database::start_transport(true);
    let config = usage::Config {
        endpoint: db.endpoint(),
        password: None,
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
        &codetether_api::migrations::bundled(),
    )
    .unwrap();
    let mut c = db.connect();
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('status-a','status-a'),('status-b','status-b'); INSERT INTO workspaces(id,tenant_id,name,path) VALUES('status-workspace','status-a','Status','/status'),('other-workspace','status-b','Other','/other')").unwrap();
    let binding = Binding {
        tenant: "status-a",
        repository: "owner/repo",
        workspace: "status-workspace",
        worker: "worker",
        model: "provider:model",
    };
    let first = event("failed");
    assert_eq!(
        accept(&config, &binding, &first, false, |_| panic!()),
        Err(Error::Forbidden)
    );
    assert_eq!(
        accept(
            &config,
            &Binding {
                repository: "different/repo",
                ..binding
            },
            &first,
            true,
            |_| panic!()
        ),
        Err(Error::Forbidden)
    );
    assert_eq!(
        accept(
            &config,
            &Binding {
                workspace: "other-workspace",
                ..binding
            },
            &first,
            true,
            |_| panic!()
        ),
        Err(Error::Forbidden)
    );
    let mut calls = 0;
    assert_eq!(
        accept(&config, &binding, &first, true, |_| {
            calls += 1;
            if calls == 2 {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        }),
        Err(Error::Forbidden)
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_status_inbox", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    assert!(accept(&config, &binding, &first, true, |_| Ok(())).unwrap());
    assert!(!accept(&config, &binding, &first, true, |_| Ok(())).unwrap());
    assert_eq!(
        accept(&config, &binding, &first, true, |_| Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
    assert_eq!(
        accept(
            &config,
            &Binding {
                worker: "changed",
                ..binding
            },
            &first,
            true,
            |_| Ok(())
        ),
        Err(Error::Conflict)
    );
    assert_eq!(
        accept(
            &config,
            &Binding {
                model: "changed",
                ..binding
            },
            &first,
            true,
            |_| Ok(())
        ),
        Err(Error::Conflict)
    );
    let next = event("another failure");
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| accept(&config, &binding, &next, true, |_| Ok(()))))
            .collect();
        let created: usize = handles
            .into_iter()
            .map(|h| usize::from(h.join().unwrap().unwrap()))
            .sum();
        assert_eq!(created, 1);
    });
    assert_eq!(
        c.query(
            "SELECT count(*)::text FROM forgejo_status_inbox WHERE state='pending_resolution'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("2".into())]]
    );
    let stored = c
        .query("SELECT intent::text FROM forgejo_status_inbox", &[])
        .unwrap();
    assert!(
        stored
            .rows
            .iter()
            .all(|row| !row[0].as_ref().unwrap().contains("do-not-store"))
    );
    for table in ["tasks", "task_runs", "forgejo_webhook_inbox"] {
        assert_eq!(
            c.query(&format!("SELECT count(*)::text FROM {table}"), &[])
                .unwrap()
                .rows,
            vec![vec![Some("0".into())]]
        );
    }
}

#[path = "forgejo_status_resolution_peer.rs"]
mod resolution_peer;
#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn stored_status_resolution_reauthorizes_and_never_overwrites_target() {
    use codetether_api::postgres::forgejo_status_resolution::resolve;
    let db = Database::start_transport(true);
    let config = usage::Config {
        endpoint: db.endpoint(),
        password: None,
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
        &codetether_api::migrations::bundled(),
    )
    .unwrap();
    let mut c = db.connect();
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('resolution','resolution'); INSERT INTO workspaces(id,tenant_id,name,path) VALUES('resolution-workspace','resolution','Resolve','/resolve')").unwrap();
    let binding = Binding {
        tenant: "resolution",
        repository: "owner/repo",
        workspace: "resolution-workspace",
        worker: "worker",
        model: "provider:model",
    };
    let event = event("failed");
    accept(&config, &binding, &event, true, |_| Ok(())).unwrap();
    let digest = event.digest().to_owned();
    drop(event); // Resolution must restart from durable data alone.
    let unused = codetether_api::forgejo::status_target::Client::new(
        "127.0.0.1:1".parse().unwrap(),
        "owner/repo",
        "token",
    )
    .unwrap();
    assert_eq!(
        resolve(&config, &binding, &digest, false, &unused, |_| panic!()),
        Err(Error::Forbidden)
    );
    assert_eq!(
        resolve(
            &config,
            &Binding {
                worker: "other",
                ..binding
            },
            &digest,
            true,
            &unused,
            |_| panic!()
        ),
        Err(Error::Conflict)
    );
    let (client, peer) = resolution_peer::start(7);
    let mut calls = 0;
    assert_eq!(
        resolve(&config, &binding, &digest, true, &client, |_| {
            calls += 1;
            if calls == 7 {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        }),
        Err(Error::Forbidden)
    );
    peer.join().unwrap();
    assert_eq!(calls, 7);
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_status_resolution", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    for _ in 0..2 {
        let (client, peer) = resolution_peer::start(7);
        let target = resolve(&config, &binding, &digest, true, &client, |_| Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(target.number, 7);
        assert_eq!(target.branch, "fix/ci");
        peer.join().unwrap();
    }
    let (client, peer) = resolution_peer::start(9);
    assert_eq!(
        resolve(&config, &binding, &digest, true, &client, |_| Ok(())),
        Err(Error::Conflict)
    );
    peer.join().unwrap();
    assert_eq!(
        c.query(
            "SELECT pull_request_number::text FROM forgejo_status_resolution",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("7".into())]]
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM tasks", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
}
