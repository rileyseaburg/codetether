//! Status updates and audit records commit together; reads enforce task tenancy.
use super::{Database, Duration};
use codetether_api::{
    json::Value,
    postgres::{execution_claim::Error, task_status_audit::history, usage},
};

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn task_status_audit_is_atomic_and_tenant_scoped() {
    let db = Database::start_transport(true);
    let config = usage::Config {
        endpoint: db.endpoint(),
        password: None,
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    let migrate = || {
        codetether_api::migrations::run(
            codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
            &codetether_api::migrations::bundled(),
        )
        .unwrap()
    };
    migrate();
    let mut c = db.connect();
    c.batch(r#"
      INSERT INTO tenants(id,realm_name) VALUES ('audit-a','audit-a'),('audit-b','audit-b');
      INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES('audit-task','audit-a','T','P','pending');
      INSERT INTO task_runs(id,task_id,tenant_id,status) VALUES('audit-run','audit-task','audit-a','queued');
      INSERT INTO task_status_audit(task_run_id,old_status,new_status,reason)
        VALUES('audit-run','created','queued','historical');
    "#).unwrap();
    assert!(migrate().applied.is_empty());
    assert_eq!(
        history(&config, "audit-a", "audit-run", 50, |_| Ok(()))
            .unwrap()
            .len(),
        1
    );
    c.batch("UPDATE task_runs SET status='queued' WHERE id='audit-run'")
        .unwrap();
    assert_eq!(
        history(&config, "audit-a", "audit-run", 50, |_| Ok(()))
            .unwrap()
            .len(),
        1
    );
    c.batch("BEGIN; UPDATE task_runs SET status='running' WHERE id='audit-run'; ROLLBACK")
        .unwrap();
    assert_eq!(
        history(&config, "audit-a", "audit-run", 50, |_| Ok(()))
            .unwrap()
            .len(),
        1
    );
    c.batch("UPDATE task_runs SET status='running' WHERE id='audit-run'")
        .unwrap();
    let mut checks = 0;
    let rows = history(&config, "audit-a", "audit-run", 1, |task| {
        checks += 1;
        assert_eq!(task["id"], Value::String("audit-task".into()));
        if checks == 1 {
            let mut contender = db.connect();
            contender.batch("SET lock_timeout='50ms'").unwrap();
            assert!(
                contender
                    .query(
                        "UPDATE tasks SET tenant_id='audit-b' WHERE id='audit-task'",
                        &[]
                    )
                    .is_err()
            );
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(checks, 2);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["old_status"], Value::String("queued".into()));
    assert_eq!(rows[0]["new_status"], Value::String("running".into()));
    assert_eq!(rows[0]["actor"], Value::String("postgres".into()));
    let Value::Object(metadata) = &rows[0]["metadata"] else {
        panic!("metadata")
    };
    assert_eq!(metadata["tenant_id"], Value::String("audit-a".into()));
    assert_eq!(metadata["task_id"], Value::String("audit-task".into()));
    assert_eq!(
        history(&config, "audit-b", "audit-run", 50, |_| panic!(
            "foreign authorization"
        )),
        Err(Error::Forbidden)
    );
    assert_eq!(
        history(&config, "audit-a", "audit-run", 50, |_| Err(
            Error::Forbidden
        )),
        Err(Error::Forbidden)
    );
    let mut checks = 0;
    assert_eq!(
        history(&config, "audit-a", "audit-run", 50, |_| {
            checks += 1;
            if checks == 2 {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        }),
        Err(Error::Forbidden)
    );
    for limit in [0, 201] {
        assert_eq!(
            history(&config, "audit-a", "audit-run", limit, |_| Ok(())),
            Err(Error::Invalid)
        );
    }
    c.batch(
        r#"
      CREATE FUNCTION reject_audit_test() RETURNS trigger LANGUAGE plpgsql AS $$
      BEGIN RAISE EXCEPTION 'audit unavailable'; END; $$;
      CREATE TRIGGER reject_audit_test BEFORE INSERT ON task_status_audit
        FOR EACH ROW EXECUTE FUNCTION reject_audit_test();
    "#,
    )
    .unwrap();
    assert!(
        c.batch("UPDATE task_runs SET status='failed' WHERE id='audit-run'")
            .is_err()
    );
    // The wire adapter closes a session after a SQL error. Inspect committed
    // state through a fresh connection, just as an application must do.
    c = db.connect();
    assert_eq!(
        c.query("SELECT status FROM task_runs WHERE id='audit-run'", &[])
            .unwrap()
            .rows,
        vec![vec![Some("running".into())]]
    );
    assert_eq!(
        history(&config, "audit-a", "audit-run", 50, |_| Ok(()))
            .unwrap()
            .len(),
        2
    );
    c.batch("DROP TRIGGER reject_audit_test ON task_status_audit; DROP FUNCTION reject_audit_test(); UPDATE task_runs SET status='completed' WHERE id='audit-run'; UPDATE task_status_audit SET created_at='2026-01-01'").unwrap();
    let rows = history(&config, "audit-a", "audit-run", 50, |_| Ok(())).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["new_status"], Value::String("completed".into()));
    assert_eq!(rows[2]["reason"], Value::String("historical".into()));
    c.batch("UPDATE task_runs SET status=NULL WHERE id='audit-run'")
        .unwrap();
    let rows = history(&config, "audit-a", "audit-run", 1, |_| Ok(())).unwrap();
    assert_eq!(rows[0]["new_status"], Value::Null);
    c.batch("UPDATE task_runs SET status='completed' WHERE id='audit-run'")
        .unwrap();
    let rows = history(&config, "audit-a", "audit-run", 1, |_| Ok(())).unwrap();
    assert_eq!(rows[0]["old_status"], Value::Null);
    c.batch("UPDATE tasks SET tenant_id='audit-b' WHERE id='audit-task'")
        .unwrap();
    assert_eq!(
        history(&config, "audit-a", "audit-run", 50, |_| Ok(())),
        Err(Error::Forbidden)
    );
    c.batch("DELETE FROM task_runs WHERE id='audit-run'")
        .unwrap();
    assert_eq!(
        c.query("SELECT count(*)::text FROM task_status_audit", &[])
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
}
