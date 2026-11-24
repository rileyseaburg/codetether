use super::{Database, Duration};
use codetether_api::{
    postgres::{
        execution_claim::Error,
        forgejo_legacy_cancel::{Outcome, Scope, cancel},
        usage,
    },
    timestamp::Timestamp,
};
#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn legacy_cancellation_is_atomic_and_running_work_requires_acknowledgment() {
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
    c.batch(r#"INSERT INTO tenants(id,realm_name) VALUES('legacy-cancel','legacy-cancel');
      INSERT INTO workspaces(id,tenant_id,name,path) VALUES('legacy-workspace','legacy-cancel','Legacy','/legacy');
      INSERT INTO workers(worker_id,name,tenant_id,capabilities) VALUES('legacy-worker','Worker','legacy-cancel','[]');
      INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,metadata) VALUES('queued','legacy-cancel','legacy-workspace','T','P','pending','{"source":"forgejo-webhook","temporal_orchestrated":true,"repo":"owner/repo","issue_number":7,"forgejo_api_url":"https://forge.example/api/v1"}');
      INSERT INTO task_runs(id,task_id,tenant_id,status) VALUES('queued-run','queued','legacy-cancel','queued');
      INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,worker_id,metadata) SELECT 'running',tenant_id,workspace_id,title,prompt,'running','legacy-worker',metadata FROM tasks WHERE id='queued';
      INSERT INTO task_runs(id,task_id,tenant_id,status,lease_owner,lease_expires_at,resume_attempt) VALUES('running-run','running','legacy-cancel','running','legacy-worker',now()+interval '1 hour',2);"#).unwrap();
    let scope = Scope {
        tenant: "legacy-cancel",
        workspace: "legacy-workspace",
        repository: "owner/repo",
        issue: 7,
        api_base: "https://forge.example/api/v1",
        task: "queued",
    };
    let now = Timestamp::now_naive_utc().unwrap();
    assert_eq!(
        cancel(&config, &scope, &now, |_, _| Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
    assert_eq!(
        cancel(&config, &Scope { issue: 8, ..scope }, &now, |_, _| Ok(())),
        Err(Error::Forbidden)
    );
    let mut lock = db.connect();
    lock.query(
        "SELECT pg_advisory_lock(hashtextextended($1,0))",
        &[Some(
            "forgejo-inbox:https://forge.example/api/v1:owner/repo:7",
        )],
    )
    .unwrap();
    assert_eq!(
        cancel(&config, &scope, &now, |_, _| Ok(())),
        Err(Error::Conflict)
    );
    drop(lock);
    let mut checks = 0;
    assert_eq!(
        cancel(&config, &scope, &now, |_, _| {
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
        c.query("SELECT status FROM tasks WHERE id='queued'", &[])
            .unwrap()
            .rows,
        vec![vec![Some("pending".into())]]
    );
    assert_eq!(
        c.query("SELECT status FROM task_runs WHERE id='queued-run'", &[])
            .unwrap()
            .rows,
        vec![vec![Some("queued".into())]]
    );
    assert_eq!(
        cancel(&config, &scope, &now, |_, _| Ok(())),
        Ok(Outcome::Cancelled)
    );
    assert_eq!(
        cancel(&config, &scope, &now, |_, _| Ok(())),
        Ok(Outcome::AlreadyTerminal)
    );
    assert_eq!(
        c.query("SELECT status FROM task_runs WHERE id='queued-run'", &[])
            .unwrap()
            .rows,
        vec![vec![Some("cancelled".into())]]
    );
    let running = Scope {
        task: "running",
        ..scope
    };
    let before=c.query("SELECT status,lease_owner,lease_expires_at::text,resume_attempt::text FROM task_runs WHERE id='running-run'",&[]).unwrap().rows;
    let mut checks = 0;
    assert_eq!(
        cancel(&config, &running, &now, |_, _| {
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
        c.query(
            "SELECT count(*)::text FROM execution_cancellation_requests",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("0".into())]]
    );
    assert_eq!(
        cancel(&config, &running, &now, |_, _| Ok(())),
        Ok(Outcome::Requested)
    );
    assert_eq!(
        cancel(&config, &running, &now, |_, _| Ok(())),
        Ok(Outcome::Requested)
    );
    assert_eq!(before,c.query("SELECT status,lease_owner,lease_expires_at::text,resume_attempt::text FROM task_runs WHERE id='running-run'",&[]).unwrap().rows);
    assert_eq!(
        c.query("SELECT status FROM tasks WHERE id='running'", &[])
            .unwrap()
            .rows,
        vec![vec![Some("running".into())]]
    );
    assert_eq!(c.query("SELECT task_id,run_id,worker_id,resume_attempt::text,acknowledged_at::text FROM execution_cancellation_requests",&[]).unwrap().rows,
      vec![vec![Some("running".into()),Some("running-run".into()),Some("legacy-worker".into()),Some("2".into()),None]]);
    c.batch("UPDATE task_runs SET lease_owner=NULL WHERE id='running-run'")
        .unwrap();
    assert_eq!(
        cancel(&config, &running, &now, |_, _| Ok(())),
        Err(Error::Conflict)
    );
}
