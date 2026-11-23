//! Owned health/rule scheduler. Pending pages are retained in memory until drained.
use super::{
    conversation_runtime::Runtime,
    execution_claim::Error,
    health_queue::Event,
    health_rules::{Continuation, Sweep},
    rule_scan::Attempt,
};
use crate::{
    json::{Object, Value},
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
pub struct Options {
    pub workspaces: Vec<String>,
    pub interval: Duration,
    pub check_limit: u32,
    pub page_size: u32,
    pub page_budget: u32,
}
impl Options {
    pub(super) fn sweep<'a>(&'a self, now: &'a Timestamp) -> Sweep<'a> {
        Sweep {
            workspaces: &self.workspaces,
            check_limit: self.check_limit,
            rule_page_size: self.page_size,
            rule_page_budget: self.page_budget,
            now,
        }
    }
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub ticks: u64,
    pub checks: u64,
    pub dispatched: u64,
    pub failed_rules: u64,
    pub publication_failed: u64,
    pub notification_failed: u64,
    pub pending: VecDeque<Continuation>,
    pub uncertain: Option<Attempt>,
    pub halted: Option<Error>,
}
struct Pinned<I> {
    identity: Arc<I>,
    tenant: String,
}
impl<I: IdentityVerifier> IdentityVerifier for Pinned<I> {
    fn verify(&self) -> Result<Object, AccessError> {
        let user = self.identity.verify()?;
        if user.get("tenant_id") != Some(&Value::String(self.tenant.clone())) {
            return Err(AccessError::Unauthenticated);
        }
        Ok(user)
    }
}
pub struct Worker {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<Status>>,
}
impl Worker {
    pub(super) fn start<I, F, E>(
        runtime: Runtime<()>,
        identity: Arc<I>,
        tenant: String,
        options: Options,
        publish: F,
    ) -> Result<Self, Error>
    where
        I: IdentityVerifier + Send + Sync + 'static,
        F: Fn(&Event) -> Result<(), E> + Send + 'static,
    {
        if options.interval < Duration::from_millis(10)
            || options.interval > Duration::from_secs(3600)
        {
            return Err(Error::Invalid);
        }
        let identity = Pinned { identity, tenant };
        let state = Arc::new(Mutex::new(Status::default()));
        let shared = state.clone();
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("health-rules".into())
            .spawn(move || {
                let mut pending = VecDeque::new();
                loop {
                    match receiver.try_recv() {
                        Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => (),
                    }
                    let result = Timestamp::now_naive_utc()
                        .map_err(|_| Error::Unavailable)
                        .and_then(|now| {
                            runtime.authorize_health_scope(&identity, &options.sweep(&now))?;
                            if pending.is_empty() {
                                runtime.sweep_health_rules(&identity, options.sweep(&now), &publish)
                            } else {
                                runtime.resume_health_rules(
                                    &identity,
                                    pending.clone(),
                                    options.page_size,
                                    options.page_budget,
                                    &now,
                                )
                            }
                        });
                    let Ok(mut status) = shared.lock() else {
                        return;
                    };
                    status.ticks = status.ticks.saturating_add(1);
                    match result {
                        Err(error) => {
                            eprintln!("Health background worker halted: {error:?}");
                            status.halted = Some(error);
                            status.pending = pending;
                            return;
                        }
                        Ok(report) => {
                            if report.health.publication_failed > 0 {
                                eprintln!("Health event publication failed for {} committed checks", report.health.publication_failed);
                            }
                            status.checks = status.checks.saturating_add(
                                (report.health.healthy
                                    + report.health.degraded
                                    + report.health.failed) as u64,
                            );
                            status.publication_failed = status
                                .publication_failed
                                .saturating_add(report.health.publication_failed as u64);
                            pending = report.pending;
                            for page in report.evaluated {
                                match page.result {
                                    Err(error) => {
                                        pending.push_front(page.request);
                                        status.halted = Some(error);
                                    }
                                    Ok(report) => {
                                        status.dispatched = status
                                            .dispatched
                                            .saturating_add(report.evaluation.dispatched);
                                        status.failed_rules = status.failed_rules.saturating_add(
                                            report.evaluation.failed_rules.len() as u64,
                                        );
                                        status.publication_failed = status
                                            .publication_failed
                                            .saturating_add(report.evaluation.publication_failed);
                                        status.notification_failed = status
                                            .notification_failed
                                            .saturating_add(report.notification_failed);
                                        if let Some(attempt) = report.evaluation.uncertain {
                                            status.uncertain = Some(attempt);
                                            status.halted = Some(Error::OutcomeUnknown);
                                        }
                                    }
                                }
                            }
                            status.pending = pending.clone();
                            if status.halted.is_some() {
                                eprintln!("Health background worker halted while processing rule pages");
                                return;
                            }
                        }
                    }
                    drop(status);
                    match receiver.recv_timeout(options.interval) {
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        _ => return,
                    }
                }
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
            state,
        })
    }
    pub(super) fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|thread| !thread.is_finished())
    }
    pub fn status(&self) -> Result<Status, Error> {
        self.state
            .lock()
            .map(|s| s.clone())
            .map_err(|_| Error::Unavailable)
    }
    pub fn shutdown(&mut self) -> Result<(), Error> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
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
