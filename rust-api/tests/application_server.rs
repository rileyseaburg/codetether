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
        execution_publisher: Arc::new(|_: &codetether_api::execution::AgentTask| Err(())),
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
        "/health/live",
        "/health/ready",
        "/missing",
        "/v1/agent/workspaces",
        "/v1/worker/tasks/stream",
        "/v1/worker/tasks/claim",
    ];
    let responses: Vec<_> = paths.iter().map(|path| client.get_json(path)).collect();
    stop.store(true, Ordering::Release);
    server.join().unwrap().unwrap();
    let statuses: Vec<_> = responses.into_iter().map(|r| r.unwrap().status).collect();
    assert_eq!(statuses, [200, 503, 404, 401, 401, 401]);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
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
