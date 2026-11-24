use super::Database;
use codetether_api::{
    forgejo::{config::Config, webhook_config},
    http::{Header, Request},
    postgres::{
        conversation_runtime::{Authenticate, Runtime},
        forgejo_webhook,
    },
};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
pub(super) fn exercise<A: Authenticate>(
    db: &Database,
    runtime: &Runtime<A>,
    allowed: &AtomicBool,
    intake: &webhook_config::Config,
    dir: &Path,
) {
    let path = dir.join("status-publication.json");
    let source = format!(
        r#"{{"address":"127.0.0.1:1","forgejo_token_file":"{}","service_token_file":"{}","interval_seconds":5,"bindings":[],"status_repositories":[{{"tenant_id":"issue-a","workspace_id":"issue-workspace","repository":"owner/repo","worker":"worker","model":"provider:model","clone_url":"https://forge.example/owner/repo.git"}}]}}"#,
        dir.join("service").display(),
        dir.join("service").display()
    );
    fs::write(&path, &source).unwrap();
    let mut request=Request{method:"POST".into(),target:"/v1/webhooks/forgejo".into(),trailers:vec![],
        headers:vec![Header{name:"X-Forgejo-Event".into(),value:b"status".to_vec()},
            Header{name:"X-Forgejo-Signature".into(),value:b"e1c0cf8ceb1b1e5ca4b7762919b39fc8432db290f8be936a0c31810ab729cfb7".to_vec()},
            Header{name:"Authorization".into(),value:b"Bearer untrusted-token".to_vec()}],
        body:br#"{"state":"failure","sha":"0123456789012345678901234567890123456789","context":"ci/test","description":"failed","repository":{"full_name":"owner/repo","token":"do-not-store"},"sender":{"login":"ci"}}"#.to_vec()};
    let disabled =
        forgejo_webhook::handle_with_status_configuration(runtime, &request, intake, || Ok(None));
    assert_eq!(disabled.status, 200);
    assert!(
        String::from_utf8(disabled.body)
            .unwrap()
            .contains("status-remediation-disabled")
    );
    let route = |request: &Request| {
        forgejo_webhook::handle_with_status_configuration(runtime, request, intake, || {
            Config::load(&path).map(Some)
        })
    };
    let accepted = route(&request);
    assert_eq!(accepted.status, 200);
    assert!(
        String::from_utf8(accepted.body)
            .unwrap()
            .contains("\"reason\":\"queued\"")
    );
    let replay = route(&request);
    assert_eq!(replay.status, 200);
    assert!(
        String::from_utf8(replay.body)
            .unwrap()
            .contains("\"duplicate\":true")
    );
    allowed.store(false, Ordering::SeqCst);
    assert_eq!(route(&request).status, 403);
    allowed.store(true, Ordering::SeqCst);
    fs::write(
        &path,
        source.replace("\"worker\":\"worker\"", "\"worker\":\"different\""),
    )
    .unwrap();
    assert_eq!(route(&request).status, 403);
    fs::write(&path, "{}").unwrap();
    assert_eq!(route(&request).status, 503);
    request.body.push(b' ');
    assert_eq!(
        forgejo_webhook::handle_with_status_configuration(runtime, &request, intake, || panic!(
            "loader ran before signature verification"
        ))
        .status,
        401
    );
    let mut c = db.connect();
    assert_eq!(
        c.query("SELECT count(*)::text FROM forgejo_status_inbox", &[])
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
