//! Replacement for the Python scratch-row retry SQL probe, using real releases.
use super::{Database, Duration};
use codetether_api::{
    conversations::worker_sync::WorkerIdentity,
    execution::AgentTask,
    json::Value,
    postgres::{
        execution_claim,
        execution_finish::{Completion, release_and_publish},
        usage,
    },
    retry::Policy,
    timestamp::Timestamp,
};

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image"]
fn transient_release_requeues_atomically_with_session_and_budget() {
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
    let mut sql = db.connect();
    sql.batch(
        r#"
        INSERT INTO tenants(id,realm_name) VALUES('retry','retry');
        INSERT INTO workers(worker_id,name,tenant_id,status,capabilities)
          VALUES('retry-worker','Retry','retry','active','[]');
        INSERT INTO workspaces(id,name,path,tenant_id,worker_id)
          VALUES('retry-workspace','Retry','/retry','retry','retry-worker');
        INSERT INTO sessions(id,workspace_id,tenant_id)
          VALUES('retry-session','retry-workspace','retry');
        INSERT INTO tasks(id,title,prompt,tenant_id,workspace_id,status,metadata)
          VALUES('retry-task','Retry','Prompt','retry','retry-workspace','pending',
            '{"repo":"owner/repo","worker_session_id":"retry-session"}');
    "#,
    )
    .unwrap();
    let worker = WorkerIdentity {
        id: "retry-worker".into(),
        tenant: "retry".into(),
    };
    let now = Timestamp::now_naive_utc().unwrap();
    let claim = execution_claim::claim(&config, &worker, "retry-task", 60, &now).unwrap();
    let Value::String(run) = &claim["run_id"] else {
        panic!("missing run")
    };
    let completion = Completion {
        task: "retry-task",
        run,
        status: "failed",
        result: None,
        error: Some("SSE stream error: error decoding response body"),
    };
    let policy = Policy::from_setting(Some("1"));
    let publications = std::cell::Cell::new(0);
    let publish = |_: &AgentTask| {
        publications.set(publications.get() + 1);
        Ok::<(), ()>(())
    };
    let foreign = WorkerIdentity {
        id: worker.id.clone(),
        tenant: "foreign".into(),
    };
    assert!(
        release_and_publish(
            &config,
            &foreign,
            &completion,
            &now,
            &policy,
            None,
            &publish
        )
        .is_err()
    );
    assert_eq!(publications.get(), 0);
    let released =
        release_and_publish(&config, &worker, &completion, &now, &policy, None, &publish).unwrap();
    assert_eq!(released.receipt["requeued"], Value::Bool(true));
    assert_eq!(publications.get(), 1);
    assert_eq!(sql.query("SELECT status,worker_id,error,metadata->>'transient_retry_attempts',metadata->>'resume_session_id',metadata->>'repo' FROM tasks WHERE id='retry-task'", &[]).unwrap().rows,
        vec![vec![Some("pending".into()), None, None, Some("1".into()), Some("retry-session".into()), Some("owner/repo".into())]]);
    assert_eq!(
        sql.query(
            "SELECT status,lease_expires_at FROM task_runs WHERE id=$1",
            &[Some(run)]
        )
        .unwrap()
        .rows,
        vec![vec![Some("failed".into()), None]]
    );
    assert!(
        release_and_publish(&config, &worker, &completion, &now, &policy, None, &publish).is_err()
    );
    assert_eq!(publications.get(), 1);
    let available = Timestamp::from_value(&released.receipt["retry_available_at"]).unwrap();
    assert_eq!(available.elapsed_utc_micros(&now), 30_000_000);
    assert!(execution_claim::claim(&config, &worker, "retry-task", 60, &now).is_err());
    let next = execution_claim::claim(&config, &worker, "retry-task", 60, &available).unwrap();
    let Value::String(next_run) = &next["run_id"] else {
        panic!("missing retry run")
    };
    assert_ne!(next_run, run);
    let next = Completion {
        run: next_run,
        ..completion
    };
    let released =
        release_and_publish(&config, &worker, &next, &available, &policy, None, &publish).unwrap();
    assert_eq!(released.receipt["requeued"], Value::Bool(false));
    assert_eq!(sql.query("SELECT status,metadata->>'transient_retry_attempts',metadata->>'resume_session_id' FROM tasks WHERE id='retry-task'", &[]).unwrap().rows,
        vec![vec![Some("failed".into()), Some("1".into()), Some("retry-session".into())]]);
}
