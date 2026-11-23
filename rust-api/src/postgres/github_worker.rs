//! Owned periodic GitHub workflow. The host supplies fresh service credentials
//! and a signing backend explicitly; neither credentials nor signatures are logged.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    github_inbox::Binding,
    github_workflow::{self, Failure, Report},
};
use crate::{
    github::{
        installation_token::Error as TokenError,
        session::{Config as SessionConfig, Session},
    },
    http::Request,
    identity::jwt::RsaPublicKey,
    json::Value,
    policy::access::IdentityVerifier,
};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
pub struct Repository {
    pub tenant: String,
    pub installation: u64,
    pub repository: String,
    pub workspace: String,
    pub worker: String,
    pub model: String,
}
impl Repository {
    fn binding(&self) -> Binding<'_> {
        Binding {
            tenant: &self.tenant,
            installation: self.installation,
            repository: &self.repository,
            workspace: &self.workspace,
            worker: &self.worker,
            model: &self.model,
        }
    }
}
pub struct Options {
    pub interval: Duration,
    pub repository: Repository,
    pub address: SocketAddr,
    pub client_id: String,
    pub public_key: RsaPublicKey,
    pub workflow: github_workflow::Options,
}
impl Options {
    fn session(&self) -> Result<Session<'_>, Error> {
        Session::new(SessionConfig {
            address: self.address,
            client_id: &self.client_id,
            key: &self.public_key,
            installation: self.repository.installation,
            repository: &self.repository.repository,
        })
        .map_err(|_| Error::Invalid)
    }
    fn validate(&self) -> Result<(), Error> {
        if self.interval < Duration::from_millis(10)
            || self.interval > Duration::from_secs(3600)
            || [
                &self.repository.tenant,
                &self.repository.workspace,
                &self.repository.worker,
                &self.repository.model,
            ]
            .iter()
            .any(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
        {
            return Err(Error::Invalid);
        }
        self.workflow.validate()?;
        self.session()?;
        Ok(())
    }
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub ticks: u64,
    pub completed_cycles: u64,
    pub halted: Option<(&'static str, Error)>,
}
#[derive(Default)]
struct State {
    status: Status,
    report: Option<Report>,
}
pub struct Worker {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<State>>,
}
/// Pin only a verified identity. Refreshed bearer bytes are allowed, but a
/// different subject may not inherit this worker's repository session.
fn bind_identity(
    authentication: &impl Authenticate,
    tenant: &str,
    subject: &mut Option<String>,
    request: &Request,
) -> Result<(), Error> {
    let identity = authentication
        .authenticate(request)
        .map_err(|_| Error::Forbidden)?;
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    if user.get("tenant_id") != Some(&Value::String(tenant.into())) {
        return Err(Error::Forbidden);
    }
    let Some(Value::String(current)) = user.get("user_id") else {
        return Err(Error::Forbidden);
    };
    if current.is_empty() || current.len() > 4096 || current.chars().any(char::is_control) {
        return Err(Error::Forbidden);
    }
    if let Some(expected) = subject {
        if current != expected {
            return Err(Error::Forbidden);
        }
    } else {
        *subject = Some(current.clone());
    }
    Ok(())
}
impl Worker {
    pub fn start<A, C, S>(
        runtime: Arc<Runtime<A>>,
        options: Options,
        mut credential: C,
        mut sign: S,
    ) -> Result<Self, Error>
    where
        A: Authenticate + Send + Sync + 'static,
        C: FnMut() -> Result<Request, Error> + Send + 'static,
        S: FnMut(&[u8]) -> Result<Vec<u8>, TokenError> + Send + 'static,
    {
        options.validate()?;
        let (stop, receiver) = mpsc::channel();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let thread = thread::Builder::new()
            .name("github-workflow".into())
            .spawn(move || {
                let mut session = match options.session() {
                    Ok(session) => session,
                    Err(error) => {
                        if let Ok(mut state) = shared.lock() {
                            state.status.halted = Some(("configuration", error));
                        }
                        return;
                    }
                };
                let binding = options.repository.binding();
                let mut subject = None;
                run(receiver, &shared, options.interval, || {
                    let request = credential().map_err(|cause| Failure {
                        phase: "service_credential",
                        cause,
                    })?;
                    bind_identity(
                        &runtime.authentication,
                        binding.tenant,
                        &mut subject,
                        &request,
                    )
                    .map_err(|cause| Failure {
                        phase: "service_identity",
                        cause,
                    })?;
                    runtime.tick_github_session(
                        &mut session,
                        &binding,
                        &request,
                        &options.workflow,
                        &mut sign,
                    )
                });
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
            state,
        })
    }
    pub fn status(&self) -> Result<Status, Error> {
        self.state
            .lock()
            .map(|s| s.status.clone())
            .map_err(|_| Error::Unavailable)
    }
    /// Retains only the latest completed cycle, bounding memory when unobserved.
    pub fn take_report(&self) -> Result<Option<Report>, Error> {
        self.state
            .lock()
            .map(|mut s| s.report.take())
            .map_err(|_| Error::Unavailable)
    }
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
    /// Signal all owned workers before joining any in-flight cycles.
    pub fn request_stop(&self) {
        if let Some(stop) = &self.stop {
            let _ = stop.send(());
        }
    }
    /// Wakes the interval wait. An already-running cycle finishes its bounded I/O.
    pub fn shutdown(&mut self) -> Result<(), Error> {
        self.request_stop();
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| Error::Unavailable)?;
        }
        Ok(())
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
fn run(
    receiver: mpsc::Receiver<()>,
    shared: &Mutex<State>,
    interval: Duration,
    mut cycle: impl FnMut() -> Result<Report, Failure>,
) {
    loop {
        match receiver.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return,
            Err(mpsc::TryRecvError::Empty) => (),
        }
        let result = cycle();
        let Ok(mut state) = shared.lock() else { return };
        state.status.ticks = state.status.ticks.saturating_add(1);
        match result {
            Ok(report) => {
                state.status.completed_cycles = state.status.completed_cycles.saturating_add(1);
                state.report = Some(report);
            }
            Err(failure) => {
                eprintln!("GitHub worker halted: {} {:?}", failure.phase, failure.cause);
                state.status.halted = Some((failure.phase, failure.cause));
                return;
            }
        }
        drop(state);
        match receiver.recv_timeout(interval) {
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            _ => return,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_identity_pin_allows_refresh_and_rejects_replacement() {
        use crate::{conversations::worker_sync, json::Object, protocol::rpc::tasks::AccessError};
        #[derive(Clone)]
        struct Auth(Option<Object>);
        impl IdentityVerifier for Auth {
            fn verify(&self) -> Result<Object, AccessError> {
                self.0.clone().ok_or(AccessError::Unauthenticated)
            }
        }
        impl worker_sync::IdentityVerifier for Auth {
            fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
                Err(worker_sync::Error::Unauthenticated)
            }
        }
        impl Authenticate for Auth {
            type Identity = Self;
            fn authenticate(&self, _: &Request) -> Result<Self, AccessError> {
                Ok(self.clone())
            }
        }
        let auth = |tenant: &str, user: &str| {
            Auth(Some(Object::from([
                ("tenant_id".into(), Value::String(tenant.into())),
                ("user_id".into(), Value::String(user.into())),
            ])))
        };
        let mut request = Request {
            method: "POST".into(),
            target: "/".into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        };
        let mut subject = None;
        for invalid in [auth("foreign", "service"), auth("tenant", ""), Auth(None)] {
            assert_eq!(
                bind_identity(&invalid, "tenant", &mut subject, &request),
                Err(Error::Forbidden)
            );
            assert!(subject.is_none());
        }
        assert_eq!(
            bind_identity(&auth("tenant", "service"), "tenant", &mut subject, &request),
            Ok(())
        );
        // Rotating credential bytes does not change the verified service principal.
        request.headers.push(crate::http::Header {
            name: "Authorization".into(),
            value: b"Bearer refreshed-fixture".to_vec(),
        });
        assert_eq!(
            bind_identity(&auth("tenant", "service"), "tenant", &mut subject, &request),
            Ok(())
        );
        for invalid in [
            auth("tenant", "replacement"),
            auth("foreign", "service"),
            Auth(None),
        ] {
            assert_eq!(
                bind_identity(&invalid, "tenant", &mut subject, &request),
                Err(Error::Forbidden)
            );
            assert_eq!(subject.as_deref(), Some("service"));
        }
        let mut turns = 0;
        let mut subject = None;
        let mut worker = worker(Duration::from_millis(10), move || {
            turns += 1;
            let caller = auth("tenant", if turns == 1 { "service" } else { "replacement" });
            bind_identity(&caller, "tenant", &mut subject, &request).map_err(|cause| Failure {
                phase: "service_identity",
                cause,
            })?;
            Ok(report())
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while worker.is_running() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(worker.status().unwrap().completed_cycles, 1);
        assert_eq!(
            worker.status().unwrap().halted,
            Some(("service_identity", Error::Forbidden))
        );
        worker.shutdown().unwrap();
    }
    fn options(address: SocketAddr) -> Options {
        use crate::{
            github::publisher_mode::Mode,
            identity::jwt::UnverifiedToken,
            json::{self, Value},
        };
        let Value::Object(f) =
            json::parse(include_str!("../../tests/fixtures/github-app-session.json")).unwrap()
        else {
            panic!()
        };
        let Value::Array(samples) = &f["samples"] else {
            panic!()
        };
        let Value::Object(sample) = &samples[0] else {
            panic!()
        };
        let Value::String(token) = &sample["token"] else {
            panic!()
        };
        let key = UnverifiedToken::parse_svid(token)
            .unwrap()
            .select_key(&json::encode(&f["jwks"]))
            .unwrap();
        Options {
            interval: Duration::from_millis(10),
            repository: Repository {
                tenant: "tenant".into(),
                installation: 7,
                repository: "owner/repo".into(),
                workspace: "workspace".into(),
                worker: "worker".into(),
                model: "model".into(),
            },
            address,
            client_id: "Iv1.example".into(),
            public_key: key,
            workflow: github_workflow::Options {
                app_slug: "codetether".into(),
                batch_size: 1,
                auto_merge: false,
                publisher: Mode::Checks,
                progress_interval_seconds: None,
            },
        }
    }
    #[test]
    fn validates_before_start_and_denies_before_signing_or_connecting() {
        use crate::{
            conversations::worker_sync,
            json::Object,
            policy::{Opa, access::IdentityVerifier},
            protocol::rpc::tasks::AccessError,
        };
        struct Deny;
        impl IdentityVerifier for Deny {
            fn verify(&self) -> Result<Object, AccessError> {
                Err(AccessError::Unauthenticated)
            }
        }
        impl worker_sync::IdentityVerifier for Deny {
            fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
                Err(worker_sync::Error::Unauthenticated)
            }
        }
        impl Authenticate for Deny {
            type Identity = Deny;
            fn authenticate(&self, _: &Request) -> Result<Deny, AccessError> {
                Err(AccessError::Unauthenticated)
            }
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let runtime = Arc::new(Runtime {
            signup: None,
            tenant_billing: None,
            billing_portal: None,
            execution_publisher: Arc::new(|_: &crate::execution::AgentTask| Ok(())),
            loops: Default::default(),
            mcp: None,
            authentication: Deny,
            database: super::super::usage::Config {
                endpoint: super::super::usage::Endpoint::Tcp(address),
                password: None,
                user: "unused".into(),
                database: "unused".into(),
                timeout: Duration::from_secs(1),
            },
            opa: Opa::new(address).unwrap(),
            roles: Default::default(),
            workers: crate::workers::ConnectedRegistry::new(1, 1).unwrap(),
            routing: Default::default(),
            local_bearer: None,
            local_runtime: None,
        });
        let mut invalid = options(address);
        invalid.interval = Duration::ZERO;
        assert!(matches!(
            Worker::start(
                runtime.clone(),
                invalid,
                || panic!("invalid credential"),
                |_| panic!("invalid signer")
            ),
            Err(Error::Invalid)
        ));
        for fail_credential in [true, false] {
            let (send, receive) = mpsc::channel();
            let mut worker = Worker::start(
                runtime.clone(),
                options(address),
                move || {
                    send.send(()).unwrap();
                    if fail_credential {
                        Err(Error::Unavailable)
                    } else {
                        Ok(Request {
                            method: "POST".into(),
                            target: "/".into(),
                            headers: vec![],
                            trailers: vec![],
                            body: vec![],
                        })
                    }
                },
                |_| panic!("denied signing"),
            )
            .unwrap();
            receive.recv_timeout(Duration::from_secs(2)).unwrap();
            worker.shutdown().unwrap();
            assert_eq!(
                worker.status().unwrap().halted,
                Some(if fail_credential {
                    ("service_credential", Error::Unavailable)
                } else {
                    ("service_identity", Error::Forbidden)
                })
            );
            assert!(worker.take_report().unwrap().is_none());
        }
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }
    fn report() -> Report {
        Report {
            recovered_reviews: vec![],
            recovered_merges: vec![],
            inbox: super::super::github_process::Outcome::Idle,
            failed_task: super::super::github_failure::Outcome::Idle,
            completed_task: super::super::github_success_runtime::Outcome::Idle,
            review: super::super::github_review_runtime::Outcome::Idle,
            fixes: vec![],
            merges: None,
            publications: Ok(github_workflow::Publications::Off),
            progress_comments: Ok(vec![]),
        }
    }
    fn worker(
        interval: Duration,
        cycle: impl FnMut() -> Result<Report, Failure> + Send + 'static,
    ) -> Worker {
        let (stop, receiver) = mpsc::channel();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let thread = thread::spawn(move || run(receiver, &shared, interval, cycle));
        Worker {
            stop: Some(stop),
            thread: Some(thread),
            state,
        }
    }
    #[test]
    fn halts_on_failed_cycle_and_retains_latest_report() {
        let (send, receive) = mpsc::channel();
        let mut count = 0;
        let mut worker = worker(Duration::from_millis(10), move || {
            count += 1;
            if count == 3 {
                send.send(()).unwrap();
                Err(Failure {
                    phase: "token_authorization",
                    cause: Error::Forbidden,
                })
            } else {
                Ok(report())
            }
        });
        receive.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.shutdown().unwrap();
        let state = worker.status().unwrap();
        assert_eq!(state.ticks, 3);
        assert_eq!(state.completed_cycles, 2);
        assert_eq!(state.halted, Some(("token_authorization", Error::Forbidden)));
        assert!(worker.take_report().unwrap().is_some());
        assert!(worker.take_report().unwrap().is_none());
        assert!(!worker.is_running());
    }
    #[test]
    fn shutdown_wakes_interval_and_stop_before_first_cycle_sends_nothing() {
        let (send, receive) = mpsc::channel();
        let mut worker = worker(Duration::from_secs(3600), move || {
            send.send(()).unwrap();
            Ok(report())
        });
        receive.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = std::time::Instant::now();
        worker.shutdown().unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(worker.status().unwrap().completed_cycles, 1);
        let (send, receive) = mpsc::channel();
        send.send(()).unwrap();
        run(
            receive,
            &Mutex::new(State::default()),
            Duration::from_secs(1),
            || panic!("stopped cycle"),
        );
    }
}
