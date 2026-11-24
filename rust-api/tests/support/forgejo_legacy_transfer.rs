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
