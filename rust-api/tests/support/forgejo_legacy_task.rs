use super::{Database, Duration};
use codetether_api::{
    forgejo::{legacy_task, review_evidence::digest},
    github::mention::Mentions,
    postgres::{
        execution_claim::Error, forgejo_issue_inbox::Binding, forgejo_legacy_task::verify,
        forgejo_legacy_transfer::Source, usage,
    },
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
};
fn peer(config: usage::Config, change: bool) -> (legacy_task::Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client =
        legacy_task::Client::new(listener.local_addr().unwrap(), "owner/repo", "test-token")
            .unwrap();
    let handle = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let request = codetether_api::http::read_request(&mut reader).unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, "/api/v1/repos/owner/repo/agent/tasks/42");
        // A writer must not be blocked by a transaction spanning provider I/O.
        let mut db = config.connect().unwrap();
        db.batch("SET lock_timeout='1s'").unwrap();
        if change {
            db.batch("UPDATE forgejo_webhook_inbox SET attempts=attempts+1")
                .unwrap();
        } else {
            db.batch("UPDATE forgejo_webhook_inbox SET attempts=attempts")
                .unwrap();
        }
        let body = r#"{"id":42,"issue_index":7,"pull_request_index":0,"operation":"fix","idempotency_key":"forgejo-comment:17:codetether/issue-7:fix","head_sha":"","metadata":{"source":"forgejo-agent","comment_id":17,"trigger_actor_login":"human"},"status":"running"}"#;
        write!(
            reader.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    (client, handle)
}
#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn legacy_task_verification_rechecks_authorization_and_snapshot_without_writes() {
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
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('legacy-task','legacy-task'); INSERT INTO workspaces(id,tenant_id,name,path) VALUES('legacy-workspace','legacy-task','Legacy','/legacy')").unwrap();
    let b = Binding {
        tenant: "legacy-task",
        workspace: "legacy-workspace",
        repository: "owner/repo",
        worker: "worker",
        model: "provider:model",
    };
    let base = "https://forge.example/api/v1";
    let mentions = Mentions::new("codetether", "");
    let source = Source {
        api_base: base,
        mentions: &mentions,
        bot: "codetether",
    };
    let id = digest(format!("{base}:owner/repo#7:comment:17").as_bytes());
    c.query("INSERT INTO forgejo_webhook_inbox(delivery_id,event,context,api_base,attempts,receipt_notified,plan,native_task_id) VALUES($1,'issue_comment','{\"repo\":\"owner/repo\",\"number\":7,\"comment_id\":17,\"is_pr\":false,\"body\":\"@codetether fix this\",\"actor_login\":\"human\"}',$2,1,true,'{\"branch\":\"main\",\"head_sha\":\"\",\"related_pr\":null}',42)",&[Some(&id),Some(base)]).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable =
        legacy_task::Client::new(listener.local_addr().unwrap(), "owner/repo", "test-token")
            .unwrap();
    drop(listener);
    assert!(matches!(
        verify(&config, &b, &id, &source, &unavailable, |_| Err(
            Error::Forbidden
        )),
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        verify(
            &config,
            &Binding {
                tenant: "other",
                ..b
            },
            &id,
            &source,
            &unavailable,
            |_| Ok(())
        ),
        Err(Error::Forbidden)
    ));
    let (provider, handle) = peer(config.clone(), false);
    let mut checks = 0;
    let before = c
        .query("SELECT to_jsonb(r)::text FROM forgejo_webhook_inbox r", &[])
        .unwrap()
        .rows;
    let verified = verify(&config, &b, &id, &source, &provider, |_| {
        checks += 1;
        Ok(())
    })
    .unwrap();
    handle.join().unwrap();
    assert_eq!(checks, 8);
    assert_eq!(verified.observation.task, 42);
    assert_eq!(verified.observation.status, "running");
    assert_eq!(verified.source_digest.len(), 64);
    assert_eq!(
        before,
        c.query("SELECT to_jsonb(r)::text FROM forgejo_webhook_inbox r", &[])
            .unwrap()
            .rows
    );
    let (provider, handle) = peer(config.clone(), true);
    assert!(matches!(
        verify(&config, &b, &id, &source, &provider, |_| Ok(())),
        Err(Error::Conflict)
    ));
    handle.join().unwrap();
    let (provider, handle) = peer(config.clone(), false);
    let mut checks = 0;
    assert!(matches!(
        verify(&config, &b, &id, &source, &provider, |_| {
            checks += 1;
            if checks == 7 {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        }),
        Err(Error::Forbidden)
    ));
    handle.join().unwrap();
    for table in ["forgejo_issue_inbox", "forgejo_legacy_transfers", "tasks"] {
        assert_eq!(
            c.query(&format!("SELECT count(*)::text FROM {table}"), &[])
                .unwrap()
                .rows,
            vec![vec![Some("0".into())]]
        );
    }
}
