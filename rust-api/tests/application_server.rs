#![cfg(unix)]
use codetether_api::{
    conversations::worker_sync,
    http::{Request, ServerConfig, client::LocalClient},
    json::Object,
    policy::{Opa, access::IdentityVerifier},
    postgres::{
        conversation_runtime::{Authenticate, Runtime},
        usage,
    },
    protocol::rpc::tasks::AccessError,
};
use std::{
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

struct NoIdentity;
impl IdentityVerifier for NoIdentity {
    fn verify(&self) -> Result<Object, AccessError> {
        Err(AccessError::Unauthenticated)
    }
}
impl worker_sync::IdentityVerifier for NoIdentity {
    fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
        Err(worker_sync::Error::Unauthenticated)
    }
}
struct Authentication {
    calls: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
}
impl Authenticate for Authentication {
    type Identity = NoIdentity;
    fn authenticate(&self, _: &Request) -> Result<NoIdentity, AccessError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(AccessError::Unauthenticated)
    }
}
impl Drop for Authentication {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}
fn runtime(calls: Arc<AtomicUsize>, dropped: Arc<AtomicBool>) -> Runtime<Authentication> {
    Runtime {
        authentication: Authentication { calls, dropped },
        // No dependency is reachable. Anonymous API requests must not attempt
        // database access or policy evaluation before authentication.
        database: usage::Config {
            password: None,
            endpoint: usage::Endpoint::Unix("/nonexistent/codetether-test-socket".into()),
            user: "test".into(),
            database: "test".into(),
            timeout: Duration::from_secs(1),
        },
        opa: Opa::new("127.0.0.1:1".parse().unwrap()).unwrap(),
        roles: Default::default(),
        loops: Default::default(),
        signup:None,tenant_billing:None,billing_portal:None,execution_publisher: Arc::new(|_: &codetether_api::execution::AgentTask| Err(())),
        mcp: None,
        workers: codetether_api::workers::ConnectedRegistry::new(3, 8).unwrap(),
        routing: Default::default(),
        local_bearer: None,
        local_runtime: None,
    }
}
#[test]
fn application_host_routes_probes_and_authenticated_apis_and_stops() {
    let calls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    let runtime = runtime(calls.clone(), dropped.clone());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(3)).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let server =
        std::thread::spawn(move || runtime.serve(listener, ServerConfig::default(), shutdown));
    // Collect results before assertions so a failure still shuts down the host.
    let paths = [
        "/.well-known/agent-card.json",
        "/health/live",
        "/health/ready",
        "/missing",
        "/v1/opencode/workers",
        "/v1/agent/workspaces",
        "/v1/worker/tasks/stream",
        "/v1/worker/tasks/claim",
        "/v1/queue/status",
        "/v1/queue/my",
        "/v1/queue/runs",
        "/v1/queue/runs/run-1",
        "/v1/worker/connected",
        "/v1/tenants/signup",
    ];
    let responses: Vec<_> = paths.iter().map(|path| client.get_json(path)).collect();
    stop.store(true, Ordering::Release);
    server.join().unwrap().unwrap();
    let card = &responses[0].as_ref().unwrap().body;
    let card = std::str::from_utf8(card).unwrap();
    assert!(card.contains("/v1/a2a"));
    assert!(card.contains("protocolVersion"));
    let statuses: Vec<_> = responses.into_iter().map(|r| r.unwrap().status).collect();
    assert_eq!(statuses, [200, 200, 503, 404, 410, 401, 401, 401, 401, 401, 401, 401, 401, 503]);
    assert_eq!(calls.load(Ordering::SeqCst), 8);
    assert!(dropped.load(Ordering::SeqCst));
}
#[test]
fn application_host_rejects_public_cleartext_listener() {
    let dropped = Arc::new(AtomicBool::new(false));
    let runtime = runtime(Arc::new(AtomicUsize::new(0)), dropped.clone());
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let error = runtime
        .serve(
            listener,
            ServerConfig::default(),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(dropped.load(Ordering::SeqCst));
}

#[test]
fn forgejo_publication_authenticates_before_storage_or_remote_access() {
    let calls = Arc::new(AtomicUsize::new(0));
    let runtime = runtime(calls.clone(), Arc::new(AtomicBool::new(false)));
    let request = Request {
        method: "POST".into(),
        target: "/internal".into(),
        headers: vec![],
        trailers: vec![],
        body: vec![],
    };
    let binding = codetether_api::postgres::forgejo_transcript::Binding {
        tenant: "tenant",
        task: "task",
        repository: "owner/repo",
        remote_task: 1,
    };
    assert_eq!(
        runtime.publish_forgejo_transcript(
            &binding,
            "127.0.0.1:1".parse().unwrap(),
            "synthetic-token",
            &request
        ),
        Err(codetether_api::postgres::forgejo_transcript::Error::Forbidden)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn configured_publisher_rejects_invalid_credentials_before_serving() {
    let folder = std::env::temp_dir().join(format!(
        "ct-forgejo-start-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&folder).unwrap();
    let service = folder.join("service");
    let config = folder.join("config.json");
    std::fs::write(&service, "invalid-credential").unwrap();
    std::fs::write(&config,format!(r#"{{"address":"127.0.0.1:1","forgejo_token_file":"{}","service_token_file":"{}","interval_seconds":20,"bindings":[{{"tenant_id":"t","task_id":"task","repository":"owner/repo","remote_task_id":7}}]}}"#,folder.join("token").display(),service.display())).unwrap();
    let publication = codetether_api::forgejo::config::Config::load(&config).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    let host = runtime(calls.clone(), dropped.clone());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let error = host
        .serve_with_publication(
            listener,
            ServerConfig::default(),
            Arc::new(AtomicBool::new(false)),
            Some(publication),
        )
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(dropped.load(Ordering::SeqCst));
    assert!(!error.to_string().contains("invalid-credential"));
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn configured_webhook_worker_rejects_credentials_before_serving() {
    let folder=std::env::temp_dir().join(format!("ct-webhook-start-{}",codetether_api::ids::Uuid::generate().unwrap().simple()));
    std::fs::create_dir_all(&folder).unwrap();
    let service=folder.join("service");
    let config=folder.join("config.json");
    std::fs::write(&service,"invalid-webhook-credential").unwrap();
    std::fs::write(&config,format!(r#"{{"tenant_id":"t","destination":"http://127.0.0.1:1/hook","service_token_file":"{}","signing_secret_file":"{}","interval_seconds":10,"batch_size":10}}"#,service.display(),folder.join("secret").display())).unwrap();
    let config=codetether_api::postgres::webhook_config::Config::load(&config).unwrap();
    let calls=Arc::new(AtomicUsize::new(0));
    let dropped=Arc::new(AtomicBool::new(false));
    let host=runtime(calls.clone(),dropped.clone());
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let error=host.serve_with_workers(listener,ServerConfig::default(),Arc::new(AtomicBool::new(false)),None,Some(config),None).unwrap_err();
    assert_eq!(error.kind(),std::io::ErrorKind::InvalidInput);
    assert_eq!(calls.load(Ordering::SeqCst),1);
    assert!(dropped.load(Ordering::SeqCst));
    assert!(!error.to_string().contains("invalid-webhook-credential"));
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn configured_email_worker_rejects_credentials_before_serving() {
    let folder=std::env::temp_dir().join(format!("ct-email-start-{}",codetether_api::ids::Uuid::generate().unwrap().simple()));
    std::fs::create_dir_all(&folder).unwrap();
    let service=folder.join("service");
    let config=folder.join("config.json");
    std::fs::write(&service,"invalid-email-credential").unwrap();
    std::fs::write(&config,format!(r#"{{"tenant_id":"t","address":"127.0.0.1:1","from_email":"sender@example.test","worker_name":"worker","service_token_file":"{}","api_key_file":"{}","interval_seconds":10,"batch_size":10}}"#,service.display(),folder.join("secret").display())).unwrap();
    let config=codetether_api::postgres::email_config::Config::load(&config).unwrap();
    let calls=Arc::new(AtomicUsize::new(0));
    let dropped=Arc::new(AtomicBool::new(false));
    let host=runtime(calls.clone(),dropped.clone());
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let error=host.serve_with_workers(listener,ServerConfig::default(),Arc::new(AtomicBool::new(false)),None,None,Some(config)).unwrap_err();
    assert_eq!(error.kind(),std::io::ErrorKind::InvalidInput);
    assert_eq!(calls.load(Ordering::SeqCst),1);
    assert!(dropped.load(Ordering::SeqCst));
    assert!(!error.to_string().contains("invalid-email-credential"));
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn remediation_route_requires_identity_before_configuration_or_database() {
    let calls=Arc::new(AtomicUsize::new(0));
    let runtime=runtime(calls.clone(),Arc::new(AtomicBool::new(false)));
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(3)).unwrap();
    let stop=Arc::new(AtomicBool::new(false));let shutdown=stop.clone();
    let server=std::thread::spawn(move ||runtime.serve(listener,ServerConfig::default(),shutdown));
    let response=client.post_json(codetether_api::postgres::forgejo_remediation_http::PATH,br#"{"repository":"owner/repo","pull_request_number":7,"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","prompt":"Fix","target_agent_name":"author","resume_session_id":"session:1","context_id":"forgejo_pr_7_4b7ac3b8dcf3e10797ad","author_provenance_id":"ctprov_0123456789abcdef","forgejo_author_login":"author","git_signer":"forgejo:author","blocking_findings":1,"nonblocking_findings":0,"finding_ids":["chunk-1-finding-1"]}"#);
    let cancellation=client.post_json(codetether_api::postgres::worker_cancellation::PATH,b"{}");
    stop.store(true,Ordering::Release);server.join().unwrap().unwrap();
    assert_eq!(response.unwrap().status,401);assert_eq!(cancellation.unwrap().status,401);assert_eq!(calls.load(Ordering::SeqCst),2);
}
