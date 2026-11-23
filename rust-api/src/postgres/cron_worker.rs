//! Owned, live-authorized cron polling; one bounded rule page per tick.
use super::{
    conversation_runtime::Runtime, execution_claim::Error, rule_dispatch::Trigger,
    rule_runtime::Page, rule_scan::Attempt,
};
use crate::{
    json::{Object, Value},
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

pub struct Options {
    pub interval: Duration,
    pub page_size: u32,
}
impl Options {
    pub(super) fn validate(&self) -> Result<(), Error> {
        if !(1..=100).contains(&self.page_size)
            || self.interval < Duration::from_millis(10)
            || self.interval > Duration::from_secs(3600)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub ticks: u64,
    pub dispatched: u64,
    pub failed_rules: u64,
    pub publication_failed: u64,
    pub notification_failed: u64,
    pub cursor: Option<String>,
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
    pub(super) fn start<I: IdentityVerifier + Send + Sync + 'static>(
        runtime: Runtime<()>,
        identity: Arc<I>,
        tenant: String,
        workspace: String,
        options: Options,
    ) -> Result<Self, Error> {
        options.validate()?;
        let identity = Pinned { identity, tenant };
        let state = Arc::new(Mutex::new(Status::default()));
        let shared = state.clone();
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("cron-rules".into())
            .spawn(move || {
                let mut cursor = None;
                loop {
                    match receiver.try_recv() {
                        Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => (),
                    }
                    let result = Timestamp::now_naive_utc()
                        .map_err(|_| Error::Unavailable)
                        .and_then(|now| {
                            runtime.evaluate_rule_page(
                                &identity,
                                &workspace,
                                Page {
                                    trigger: Trigger::Cron,
                                    after: cursor.as_deref(),
                                    limit: options.page_size,
                                    now: &now,
                                },
                            )
                        });
                    let Ok(mut status) = shared.lock() else {
                        return;
                    };
                    status.ticks = status.ticks.saturating_add(1);
                    match result {
                        Err(error) => {
                            eprintln!("Cron background worker halted: {error:?}");
                            status.halted = Some(error);
                            return;
                        }
                        Ok(report) => {
                            status.dispatched = status
                                .dispatched
                                .saturating_add(report.evaluation.dispatched);
                            status.failed_rules = status
                                .failed_rules
                                .saturating_add(report.evaluation.failed_rules.len() as u64);
                            status.publication_failed = status
                                .publication_failed
                                .saturating_add(report.evaluation.publication_failed);
                            status.notification_failed = status
                                .notification_failed
                                .saturating_add(report.notification_failed);
                            if let Some(attempt) = report.evaluation.uncertain {
                                status.uncertain = Some(attempt);
                                status.halted = Some(Error::OutcomeUnknown);
                                return;
                            }
                            cursor = report.evaluation.next_cursor;
                            status.cursor = cursor.clone();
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
