use super::Database;
use codetether_api::{
    http::Request,
    postgres::{
        conversation_runtime::{Authenticate, Runtime},
        forgejo_legacy_cancel_http::PATH,
    },
    timestamp::Timestamp,
};
use std::sync::atomic::{AtomicBool, Ordering};
pub(super) fn exercise<A: Authenticate>(db: &Database, runtime: &Runtime<A>, allowed: &AtomicBool) {
    let mut c = db.connect();
    c.batch(r#"INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,metadata) VALUES('http-cancel-pending','issue-a','issue-workspace','T','P','pending','{"source":"forgejo-webhook","temporal_orchestrated":true,"repo":"owner/repo","issue_number":77,"forgejo_api_url":"https://forge.example/api/v1"}');
    INSERT INTO task_runs(id,task_id,tenant_id,status) VALUES('http-cancel-pending-run','http-cancel-pending','issue-a','queued');
    INSERT INTO workers(worker_id,name,tenant_id,capabilities) VALUES('http-cancel-worker','Worker','issue-a','[]');
    INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,worker_id,metadata) SELECT 'http-cancel-running',tenant_id,workspace_id,title,prompt,'running','http-cancel-worker',metadata FROM tasks WHERE id='http-cancel-pending';
    INSERT INTO task_runs(id,task_id,tenant_id,status,lease_owner,lease_expires_at) VALUES('http-cancel-running-run','http-cancel-running','issue-a','running','http-cancel-worker',now()+interval '1 hour');"#).unwrap();
    let request = |id: &str| {
        Request{method:"POST".into(),target:PATH.into(),headers:vec![],trailers:vec![],body:format!(r#"{{"tenant_id":"issue-a","workspace_id":"issue-workspace","repository":"owner/repo","task_id":"{id}","api_base":"https://forge.example/api/v1","issue_number":77}}"#).into_bytes()}
    };
    let now = Timestamp::now_naive_utc().unwrap();
    allowed.store(false, Ordering::SeqCst);
    assert_eq!(
        runtime
            .handle(&request("http-cancel-pending"), &now)
            .unwrap()
            .status,
        403
    );
    allowed.store(true, Ordering::SeqCst);
    assert_eq!(
        runtime
            .handle(&request("http-cancel-pending"), &now)
            .unwrap()
            .status,
        200
    );
    assert_eq!(
        c.query(
            "SELECT status FROM task_runs WHERE id='http-cancel-pending-run'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("cancelled".into())]]
    );
    let r = runtime
        .handle(&request("http-cancel-running"), &now)
        .unwrap();
    assert_eq!(r.status, 202);
    assert!(
        std::str::from_utf8(&r.body)
            .unwrap()
            .contains("\"cancellation_complete\":false")
    );
    assert_eq!(
        runtime
            .handle(&request("http-cancel-running"), &now)
            .unwrap()
            .status,
        202
    );
    assert_eq!(
        c.query(
            "SELECT status,lease_owner FROM task_runs WHERE id='http-cancel-running-run'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![
            Some("running".into()),
            Some("http-cancel-worker".into())
        ]]
    );
    assert_eq!(c.query("SELECT count(*)::text FROM execution_cancellation_requests WHERE task_id='http-cancel-running'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    let mut foreign = request("http-cancel-running");
    foreign.body = String::from_utf8(foreign.body)
        .unwrap()
        .replace("issue-a", "issue-b")
        .into_bytes();
    assert_eq!(runtime.handle(&foreign, &now).unwrap().status, 403);
    c.batch("DELETE FROM execution_cancellation_requests WHERE task_id='http-cancel-running'; DELETE FROM task_runs WHERE id IN ('http-cancel-pending-run','http-cancel-running-run'); DELETE FROM tasks WHERE id IN ('http-cancel-pending','http-cancel-running'); DELETE FROM workers WHERE worker_id='http-cancel-worker'").unwrap();
}
