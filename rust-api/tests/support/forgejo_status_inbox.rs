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

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn status_admission_is_atomic_and_deduplicates_changed_diagnostics() {
    use codetether_api::postgres::forgejo_status_admission::{Sources, admit};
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
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('admit-status','admit-status'); INSERT INTO workspaces(id,tenant_id,name,path) VALUES('admit-status-workspace','admit-status','Admit','/admit')").unwrap();
    let b = Binding {
        tenant: "admit-status",
        repository: "owner/repo",
        workspace: "admit-status-workspace",
        worker: "worker",
        model: "provider:model",
    };
    let first = event("failed");
    let changed = event("another failure");
    accept(&config, &b, &first, true, |_| Ok(())).unwrap();
    accept(&config, &b, &changed, true, |_| Ok(())).unwrap();
    let now = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let (status, checkout, peer) = resolution_peer::admission(7);
    let mut calls = 0;
    let error = admit(
        &config,
        &b,
        first.digest(),
        &Sources {
            enabled: true,
            status: &status,
            checkout: &checkout,
        },
        &now,
        |_| {
            calls += 1;
            if calls == 16 {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    peer.join().unwrap();
    assert_eq!(error, Error::Forbidden);
    assert_eq!(calls, 16);
    for table in ["tasks", "task_runs", "forgejo_status_admissions"] {
        assert_eq!(
            c.query(&format!("SELECT count(*)::text FROM {table}"), &[])
                .unwrap()
                .rows,
            vec![vec![Some("0".into())]]
        );
    }
    let mut original = None;
    for (event, created) in [(&first, true), (&first, false), (&changed, false)] {
        let (status, checkout, peer) = resolution_peer::admission(7);
        let admitted = admit(
            &config,
            &b,
            event.digest(),
            &Sources {
                enabled: true,
                status: &status,
                checkout: &checkout,
            },
            &now,
            |_| Ok(()),
        )
        .unwrap();
        peer.join().unwrap();
        assert_eq!(admitted.created, created);
        if let Some(ref task) = original {
            assert_eq!(&admitted.task, task)
        } else {
            original = Some(admitted.task.clone())
        }
    }
    assert_eq!(c.query("SELECT agent_type,metadata->>'workflow_stage',metadata->'post_clone_task'->>'agent_type',metadata->'post_clone_task'->'metadata'->>'pr_head_sha',metadata->>'git_url' FROM tasks",&[]).unwrap().rows,
        vec![vec![Some("clone_repo".into()),Some("prepare".into()),Some("build".into()),Some("0123456789012345678901234567890123456789".into()),Some("https://forge.example/owner/repo.git".into())]]);
    assert_eq!(c.query("SELECT status,task_timeout_seconds::text,priority::text,target_agent_name FROM task_runs",&[]).unwrap().rows,
        vec![vec![Some("queued".into()),Some("604800".into()),Some("500".into()),Some("worker".into())]]);
    // Exercise the real native claim/completion boundary and clone continuation.
    use codetether_api::{
        conversations::worker_sync::WorkerIdentity,
        postgres::{
            execution_claim,
            execution_finish::{self, Completion},
        },
    };
    c.batch("INSERT INTO workers(worker_id,name,tenant_id,status) VALUES('status-worker','worker','admit-status','active'); UPDATE workspaces SET worker_id='status-worker' WHERE id='admit-status-workspace'").unwrap();
    let worker = WorkerIdentity {
        id: "status-worker".into(),
        tenant: "admit-status".into(),
    };
    let parent = original.unwrap();
    let claim = execution_claim::claim(&config, &worker, &parent, 3600, &now).unwrap();
    let run = match &claim["run_id"] {
        codetether_api::json::Value::String(s) => s.clone(),
        _ => panic!(),
    };
    let completion = Completion {
        task: &parent,
        run: &run,
        status: "completed",
        result: Some("prepared"),
        error: None,
    };
    execution_finish::finish(&config, &worker, &completion, &now).unwrap();
    assert_eq!(
        execution_finish::finish(&config, &worker, &completion, &now),
        Err(Error::Conflict)
    );
    let children = c
        .query(
            "SELECT task_id FROM post_clone_admissions WHERE parent_task_id=$1",
            &[Some(&parent)],
        )
        .unwrap();
    assert_eq!(children.rows.len(), 1);
    let child = children.rows[0][0].clone().unwrap();
    let claim = execution_claim::claim(&config, &worker, &child, 3600, &now).unwrap();
    let run = match &claim["run_id"] {
        codetether_api::json::Value::String(s) => s.clone(),
        _ => panic!(),
    };
    execution_finish::finish(
        &config,
        &worker,
        &Completion {
            task: &child,
            run: &run,
            status: "completed",
            result: Some("repaired"),
            error: None,
        },
        &now,
    )
    .unwrap();
    assert_eq!(c.query("SELECT agent_type,status,metadata->>'workflow_stage',metadata->>'git_branch' FROM tasks WHERE id=$1",&[Some(&child)]).unwrap().rows,
        vec![vec![Some("build".into()),Some("completed".into()),Some("fix".into()),Some("fix/ci".into())]]);
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn status_scheduler_admits_once_and_skips_completed_intake() {
    use codetether_api::postgres::{
        forgejo_status_admission::Sources, forgejo_status_scheduler::tick,
    };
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
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('poll-status','poll-status'); INSERT INTO workspaces(id,tenant_id,name,path) VALUES('poll-workspace','poll-status','Poll','/poll')").unwrap();
    let binding = Binding {
        tenant: "poll-status",
        repository: "owner/repo",
        workspace: "poll-workspace",
        worker: "worker",
        model: "provider:model",
    };
    accept(&config, &binding, &event("failed"), true, |_| Ok(())).unwrap();
    let (status, checkout, peer) = resolution_peer::admission(7);
    let sources = Sources {
        enabled: true,
        status: &status,
        checkout: &checkout,
    };
    let now = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let report = tick(&config, &binding, &sources, None, &now, |_| Ok(())).unwrap();
    peer.join().unwrap();
    assert_eq!(report.admitted, 1);
    assert_eq!(report.reused, 0);
    assert!(report.deferred.is_empty());
    assert!(report.next.is_none());
    // The peer has closed. A second tick must not need another provider read.
    let report = tick(&config, &binding, &sources, None, &now, |_| Ok(())).unwrap();
    assert_eq!(report.admitted + report.reused, 0);
    assert!(report.deferred.is_empty());
    let disabled = Sources {
        enabled: false,
        ..sources
    };
    assert!(matches!(
        tick(&config, &binding, &disabled, None, &now, |_| panic!()),
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        tick(&config, &binding, &sources, None, &now, |_| Err(
            Error::Forbidden
        )),
        Err(Error::Forbidden)
    ));
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_status_admissions", &[])
            .unwrap()
            .rows,
        vec![vec![Some("1".into())]]
    );
}
