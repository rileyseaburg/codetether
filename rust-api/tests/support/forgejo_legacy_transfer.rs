use super::{Database, Duration};
use codetether_api::{
    forgejo::review_evidence::digest,
    github::mention::Mentions,
    json::{self, Object, Value},
    postgres::{
        execution_claim::Error,
        forgejo_issue_inbox::Binding,
        forgejo_legacy_transfer::{Outcome, Source, transfer},
        usage,
    },
};
#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn pristine_legacy_receipts_transfer_atomically_under_old_worker_lock() {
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
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('transfer-a','transfer-a'); INSERT INTO workspaces(id,tenant_id,name,path) VALUES('transfer-workspace','transfer-a','Transfer','/transfer')").unwrap();
    let binding = Binding {
        tenant: "transfer-a",
        repository: "owner/repo",
        workspace: "transfer-workspace",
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
    let key = "owner/repo#7:issues:body";
    let id = digest(format!("{base}:{key}").as_bytes());
    let context = json::encode(&Value::Object(Object::from([
        ("repo".into(), Value::String("owner/repo".into())),
        ("number".into(), 7_u64.into()),
        ("comment_id".into(), 0_u64.into()),
        ("is_pr".into(), Value::Bool(false)),
        ("body".into(), Value::String("@codetether fix this".into())),
        ("actor_login".into(), Value::String("human".into())),
        (
            "html_url".into(),
            Value::String("https://forge.example/owner/repo/issues/7".into()),
        ),
    ])));
    c.query("INSERT INTO forgejo_webhook_inbox(delivery_id,event,context,api_base) VALUES($1,'issues',$2::jsonb,$3)",&[Some(&id),Some(&context),Some(base)]).unwrap();
    let mut lock = db.connect();
    lock.query(
        "SELECT pg_advisory_lock(hashtextextended($1,0))",
        &[Some(&format!("forgejo-inbox:{base}:owner/repo:7"))],
    )
    .unwrap();
    assert_eq!(
        transfer(&config, &binding, &id, &source, |_| Ok(())),
        Err(Error::Conflict)
    );
    lock.query("SELECT pg_advisory_unlock_all()", &[]).unwrap();
    let mut calls = 0;
    assert_eq!(
        transfer(&config, &binding, &id, &source, |_| {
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
        c.query(
            "SELECT state FROM forgejo_webhook_inbox WHERE delivery_id=$1",
            &[Some(&id)]
        )
        .unwrap()
        .rows,
        vec![vec![Some("pending".into())]]
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_issue_inbox", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_legacy_transfers", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    // Any observed attempt or preparation evidence requires reconciliation instead.
    for change in [
        "attempts=1",
        "receipt_notified=true",
        "plan='{}'::jsonb",
        "native_task_id=42",
        "result='{}'::jsonb",
    ] {
        c.batch(&format!("UPDATE forgejo_webhook_inbox SET {change}"))
            .unwrap();
        assert_eq!(
            transfer(&config, &binding, &id, &source, |_| Ok(())),
            Ok(Outcome::RequiresReconciliation)
        );
        c.batch("UPDATE forgejo_webhook_inbox SET attempts=0,receipt_notified=false,plan=NULL,native_task_id=NULL,result=NULL").unwrap();
    }
    c.query("INSERT INTO forgejo_webhook_inbox(delivery_id,event,context,api_base) VALUES('other','issue_comment',$1::jsonb,$2)",&[Some(&context),Some(base)]).unwrap();
    assert_eq!(
        transfer(&config, &binding, &id, &source, |_| Ok(())),
        Ok(Outcome::RequiresReconciliation)
    );
    c.batch("DELETE FROM forgejo_webhook_inbox WHERE delivery_id='other'")
        .unwrap();
    let foreign = Source {
        api_base: "https://different.example/api/v1",
        ..source
    };
    assert_eq!(
        transfer(&config, &binding, &id, &foreign, |_| Ok(())),
        Err(Error::Forbidden)
    );
    assert_eq!(
        transfer(&config, &binding, &id, &source, |_| Ok(())),
        Ok(Outcome::Transferred)
    );
    assert_eq!(
        transfer(&config, &binding, &id, &source, |_| Ok(())),
        Ok(Outcome::Duplicate)
    );
    assert_eq!(
        transfer(
            &config,
            &Binding {
                worker: "different",
                ..binding
            },
            &id,
            &source,
            |_| Ok(())
        ),
        Err(Error::Conflict)
    );
    assert_eq!(
        transfer(&config, &binding, &id, &source, |_| Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
    assert_eq!(
        c.query(
            "SELECT state,context::text FROM forgejo_webhook_inbox WHERE delivery_id=$1",
            &[Some(&id)]
        )
        .unwrap()
        .rows[0][0],
        Some("acknowledged".into())
    );
    let row = c
        .query(
            "SELECT context::text FROM forgejo_webhook_inbox WHERE delivery_id=$1",
            &[Some(&id)],
        )
        .unwrap()
        .rows[0][0]
        .clone()
        .unwrap();
    assert_eq!(json::parse(&row).unwrap(), json::parse(&context).unwrap());
    assert_eq!(
        c.query(
            "SELECT delivery_key,worker,model FROM forgejo_issue_inbox",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![
            Some(key.into()),
            Some("worker".into()),
            Some("provider:model".into())
        ]]
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_legacy_transfers", &[])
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

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn pristine_legacy_groups_preserve_order_and_transfer_all_or_none() {
    use codetether_api::postgres::{
        forgejo_issue_consumer, forgejo_issue_plans::Target, forgejo_legacy_group as group,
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
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('group-a','group-a'); INSERT INTO workspaces(id,tenant_id,name,path) VALUES('group-workspace','group-a','Group','/group')").unwrap();
    let b = Binding {
        tenant: "group-a",
        repository: "owner/repo",
        workspace: "group-workspace",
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
    assert_eq!(
        group::transfer(&config, &b, 7, &source, |_| Ok(())),
        Ok(group::Outcome::Empty)
    );
    let mut order = vec![];
    for comment in [17_u64, 18, 19] {
        let key = format!("owner/repo#7:comment:{comment}");
        let id = digest(format!("{base}:{key}").as_bytes());
        let context = json::encode(&Value::Object(Object::from([
            ("repo".into(), Value::String("owner/repo".into())),
            ("number".into(), 7_u64.into()),
            ("comment_id".into(), comment.into()),
            ("is_pr".into(), Value::Bool(false)),
            ("body".into(), Value::String("@codetether fix this".into())),
            ("actor_login".into(), Value::String("human".into())),
        ])));
        c.query("INSERT INTO forgejo_webhook_inbox(delivery_id,event,context,api_base,received_at) VALUES($1,'issue_comment',$2::jsonb,$3,'2020-01-01T00:00:00Z')",&[Some(&id),Some(&context),Some(base)]).unwrap();
        order.push((id, key));
    }
    order.sort();
    c.query(
        "UPDATE forgejo_webhook_inbox SET attempts=1 WHERE delivery_id=$1",
        &[Some(&order[1].0)],
    )
    .unwrap();
    assert_eq!(
        group::transfer(&config, &b, 7, &source, |_| Ok(())),
        Ok(group::Outcome::RequiresReconciliation)
    );
    c.batch("UPDATE forgejo_webhook_inbox SET attempts=0")
        .unwrap();
    let mut checks = 0;
    assert_eq!(
        group::transfer(&config, &b, 7, &source, |_| {
            checks += 1;
            if checks == 2 {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        }),
        Err(Error::Forbidden)
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_issue_inbox", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_legacy_transfers", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    assert_eq!(
        c.query(
            "SELECT count(*)::text FROM forgejo_webhook_inbox WHERE state='pending'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("3".into())]]
    );
    assert_eq!(
        group::transfer(&config, &b, 7, &source, |_| Ok(())),
        Ok(group::Outcome::Transferred(3))
    );
    assert_eq!(
        group::transfer(&config, &b, 7, &source, |_| Ok(())),
        Ok(group::Outcome::Duplicate(3))
    );
    assert_eq!(
        group::transfer(
            &config,
            &Binding {
                worker: "different",
                ..b
            },
            7,
            &source,
            |_| Ok(())
        ),
        Err(Error::Conflict)
    );
    let observed=c.query("SELECT delivery_key,legacy_delivery_order FROM forgejo_issue_inbox ORDER BY next_dispatch_at,received_at,COALESCE(legacy_delivery_order,delivery_key),delivery_key",&[]).unwrap().rows;
    assert_eq!(
        observed,
        order
            .iter()
            .map(|(id, key)| vec![Some(key.clone()), Some(id.clone())])
            .collect::<Vec<_>>()
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let target = Target {
        address,
        clone_url: "https://forge.example/owner/repo.git",
        token: "test-token",
    };
    for (_, expected) in order {
        let forgejo_issue_consumer::Outcome::Failed { key, .. } =
            forgejo_issue_consumer::consume_one(&config, &b, &target, |_| Ok(())).unwrap()
        else {
            panic!("closed test provider must fail after selecting a receipt")
        };
        assert_eq!(key, expected);
    }
    assert_eq!(
        c.query("SELECT count(*)::text FROM tasks", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    assert_eq!(
        c.query(
            "SELECT count(*)::text FROM forgejo_webhook_inbox WHERE state='acknowledged'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("3".into())]]
    );
    // Exercise bounded automatic discovery without starving later attempted groups.
    use codetether_api::postgres::forgejo_legacy_scheduler as scheduler;
    for issue in 20_u64..30 {
        let key = format!("owner/repo#{issue}:issues:body");
        let id = digest(format!("{base}:{key}").as_bytes());
        let context = json::encode(&Value::Object(Object::from([
            ("repo".into(), Value::String("owner/repo".into())),
            ("number".into(), issue.into()),
            ("comment_id".into(), 0_u64.into()),
            ("is_pr".into(), Value::Bool(false)),
            ("body".into(), Value::String("@codetether fix this".into())),
            ("actor_login".into(), Value::String("human".into())),
        ])));
        c.query("INSERT INTO forgejo_webhook_inbox(delivery_id,event,context,api_base,attempts) VALUES($1,'issues',$2::jsonb,$3,$4::integer)",
            &[Some(&id),Some(&context),Some(base),Some(if issue == 20 {"0"} else {"1"})]).unwrap();
    }
    let mut checks = 0;
    assert!(matches!(
        scheduler::tick(&config, &b, &source, None, |_| {
            checks += 1;
            if checks == 2 {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        }),
        Err(Error::Forbidden)
    ));
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_issue_inbox", &[])
            .unwrap()
            .rows,
        vec![vec![Some("3".into())]]
    );
    let first = scheduler::tick(&config, &b, &source, None, |_| Ok(())).unwrap();
    assert_eq!(first.next, Some(27));
    assert_eq!(first.transferred, 1);
    assert_eq!(first.reconciliation, (21..28).collect::<Vec<_>>());
    assert!(first.deferred.is_empty());
    let second = scheduler::tick(&config, &b, &source, first.next, |_| Ok(())).unwrap();
    assert_eq!(second.next, None);
    assert_eq!(second.transferred, 0);
    assert_eq!(second.reconciliation, vec![28, 29]);
    assert!(second.deferred.is_empty());
    assert!(matches!(
        scheduler::tick(&config, &b, &source, Some(0), |_| Ok(())),
        Err(Error::Invalid)
    ));
}
