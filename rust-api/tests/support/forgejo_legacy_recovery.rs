use super::{Database, Duration};
use codetether_api::postgres::{
    execution_claim::Error,
    forgejo_issue_inbox::Binding,
    forgejo_legacy_recovery::{self, Assessment},
    usage,
};

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn legacy_recovery_snapshot_is_authorized_read_only_and_detects_existing_work() {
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
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('recovery-a','recovery-a'),('recovery-b','recovery-b'); INSERT INTO workspaces(id,tenant_id,name,path) VALUES('recovery-workspace','recovery-a','Recovery','/recovery'),('foreign-workspace','recovery-b','Other','/other')").unwrap();
    let binding = Binding {
        tenant: "recovery-a",
        repository: "owner/repo",
        workspace: "recovery-workspace",
        worker: "worker",
        model: "provider:model",
    };
    let key = "owner/repo#7:issues:body";
    assert_eq!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Ok(())),
        Ok(Assessment::Missing)
    );
    // Discovery never creates the obsolete table when it is absent.
    assert_eq!(
        c.query(
            "SELECT to_regclass('forgejo_webhook_deliveries')::text",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![None]]
    );
    c.batch("CREATE TABLE forgejo_webhook_deliveries(delivery_key TEXT PRIMARY KEY,repo TEXT NOT NULL,issue_number INTEGER,event TEXT,claimed_at TIMESTAMPTZ NOT NULL DEFAULT now()); INSERT INTO forgejo_webhook_deliveries(delivery_key,repo,issue_number,event) VALUES('owner/repo#7:issues:body','owner/repo',7,'issues')").unwrap();
    assert_eq!(
        forgejo_legacy_recovery::inspect(
            &config,
            &Binding {
                workspace: "foreign-workspace",
                ..binding
            },
            key,
            |_| panic!("foreign workspace authorized")
        ),
        Err(Error::Forbidden)
    );
    assert_eq!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
    let mut checks = 0;
    assert_eq!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| {
            checks += 1;
            if checks == 2 {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        }),
        Err(Error::Forbidden)
    );
    let first = forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Ok(())).unwrap();
    assert!(matches!(&first, Assessment::Candidate(_)));
    assert_eq!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Ok(())).unwrap(),
        first
    );
    exercise_provider(&config, &binding, false);
    exercise_provider(&config, &binding, true);
    c.batch("UPDATE forgejo_webhook_deliveries SET claimed_at=claimed_at + interval '1 second'")
        .unwrap();
    assert_ne!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Ok(())).unwrap(),
        first
    );
    c.batch("INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,metadata) VALUES('existing','recovery-a','recovery-workspace','existing','existing','completed','{\"source\":\"forgejo-webhook\",\"repo\":\"owner/repo\",\"issue_number\":7}')").unwrap();
    assert_eq!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Ok(())),
        Ok(Assessment::Blocked("existing-work"))
    );
    c.batch("DELETE FROM tasks WHERE id='existing'; INSERT INTO forgejo_webhook_inbox(delivery_id,event,context,api_base) VALUES('old','issues','{\"repo\":\"owner/repo\",\"number\":7}','https://forge.example/api/v1')").unwrap();
    assert_eq!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Ok(())),
        Ok(Assessment::Blocked("existing-legacy-receipt"))
    );
    c.batch("DELETE FROM forgejo_webhook_inbox WHERE delivery_id='old'; INSERT INTO forgejo_issue_inbox(tenant_id,repository,delivery_key,event_name,payload_digest,workspace_id,worker,model,context) VALUES('recovery-a','owner/repo','owner/repo#7:comment:17','issue_comment','digest','recovery-workspace','worker','provider:model','{\"number\":7}')").unwrap();
    assert_eq!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Ok(())),
        Ok(Assessment::Blocked("existing-native-receipt"))
    );
    assert_eq!(
        forgejo_legacy_recovery::inspect(
            &config,
            &Binding {
                worker: "different",
                ..binding
            },
            key,
            |_| Ok(())
        ),
        Err(Error::Conflict)
    );
    c.batch(
        "DELETE FROM forgejo_issue_inbox; UPDATE forgejo_webhook_deliveries SET repo='other/repo'",
    )
    .unwrap();
    assert_eq!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Ok(())),
        Err(Error::Forbidden)
    );
    c.batch("UPDATE forgejo_webhook_deliveries SET repo='owner/repo',issue_number=8")
        .unwrap();
    assert_eq!(
        forgejo_legacy_recovery::inspect(&config, &binding, key, |_| Ok(())),
        Err(Error::Invalid)
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM tasks", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_issue_inbox", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_webhook_deliveries", &[])
            .unwrap()
            .rows,
        vec![vec![Some("1".into())]]
    );
    c.batch("UPDATE forgejo_webhook_deliveries SET issue_number=7")
        .unwrap();
    exercise_admission(&config, &binding);
}

fn provider(
    config: &usage::Config,
    mutate: bool,
) -> (
    codetether_api::forgejo::legacy_recovery::Client,
    std::thread::JoinHandle<()>,
) {
    use codetether_api::forgejo::legacy_recovery::Client;
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        thread,
        time::Instant,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "owner/repo", "test-token").unwrap();
    let database = config.clone();
    let peer = thread::spawn(move || {
        let mut responses = vec![
            (
                "/api/v1/repos/owner/repo/agent/tasks?issue_index=7&limit=1",
                r#"{"tasks":[],"total_count":0}"#,
            ),
            (
                "/api/v1/repos/owner/repo/issues/7",
                r#"{"number":7,"state":"open","body":"@codetether fix this","user":{"login":"human"}}"#,
            ),
            ("/api/v1/repos/owner/repo", r#"{"full_name":"owner/repo"}"#),
        ];
        if mutate {
            responses.truncate(1);
        }
        listener.set_nonblocking(true).unwrap();
        for (path, body) in responses {
            let deadline = Instant::now() + Duration::from_secs(10);
            let stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing {path}");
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
            assert_eq!(request.target, path);
            assert_eq!(request.method, "GET");
            if mutate {
                database.connect().unwrap().query("UPDATE forgejo_webhook_deliveries SET claimed_at=claimed_at+interval '1 second'",&[]).unwrap();
            }
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, peer)
}

fn exercise_provider(config: &usage::Config, binding: &Binding<'_>, mutate: bool) {
    use codetether_api::github::mention::Mentions;
    use forgejo_legacy_recovery::{Source, Verification};
    let (client, peer) = provider(config, mutate);
    let mentions = Mentions::new("codetether", "");
    let source = Source {
        client: &client,
        mentions: &mentions,
        bot: "codetether",
    };
    let result = forgejo_legacy_recovery::verify(
        config,
        binding,
        "owner/repo#7:issues:body",
        &source,
        |_| Ok(()),
    );
    peer.join().unwrap();
    if mutate {
        assert!(matches!(result, Err(Error::Conflict)));
    } else {
        let Verification::Eligible { event, .. } = result.unwrap() else {
            panic!("eligible delivery expected")
        };
        assert_eq!(event.delivery_key(), "owner/repo#7:issues:body");
    }
}

fn exercise_admission(config: &usage::Config, binding: &Binding<'_>) {
    use codetether_api::{
        github::mention::Mentions,
        postgres::forgejo_legacy_admission::{Outcome, recover},
    };
    use forgejo_legacy_recovery::Source;
    let mentions = Mentions::new("codetether", "");
    let key = "owner/repo#7:issues:body";
    let mut c = config.connect().unwrap();
    for deny in [true, false] {
        let (client, peer) = provider(config, false);
        let source = Source {
            client: &client,
            mentions: &mentions,
            bot: "codetether",
        };
        let mut checks = 0;
        let outcome = recover(config, binding, key, &source, |_| {
            checks += 1;
            if checks == 20 && !deny {
                assert_writers_blocked(config);
            }
            if checks == 20 && deny {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        });
        peer.join().unwrap();
        assert_eq!(checks, 20, "exercise the final pre-commit authorization");
        if deny {
            assert_eq!(outcome, Err(Error::Forbidden));
            assert_eq!(
                c.query("SELECT count(*)::text FROM forgejo_issue_inbox", &[])
                    .unwrap()
                    .rows,
                vec![vec![Some("0".into())]]
            );
        } else {
            assert_eq!(
                outcome,
                Ok(Outcome::Queued {
                    delivery_key: key.into()
                })
            );
            // The closed provider proves that replay finishes from durable local state.
            assert_eq!(
                recover(config, binding, key, &source, |_| Ok(())),
                Ok(Outcome::Local(Assessment::Blocked(
                    "existing-native-receipt"
                )))
            );
        }
    }
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_issue_inbox", &[])
            .unwrap()
            .rows,
        vec![vec![Some("1".into())]]
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_webhook_deliveries", &[])
            .unwrap()
            .rows,
        vec![vec![Some("1".into())]]
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM tasks", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
}

fn assert_writers_blocked(config: &usage::Config) {
    for statement in [
        "UPDATE tasks SET status=status WHERE false",
        "UPDATE forgejo_webhook_inbox SET state=state WHERE false",
        "UPDATE forgejo_issue_inbox SET worker=worker WHERE false",
        "UPDATE forgejo_webhook_deliveries SET event=event WHERE false",
    ] {
        let mut competing = config.connect().unwrap();
        competing.batch("SET lock_timeout='50ms'").unwrap();
        assert!(
            matches!(competing.query(statement,&[]),Err(codetether_api::postgres::Error::Server(code)) if code == *b"55P03")
        );
    }
}
