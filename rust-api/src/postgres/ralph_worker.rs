//! Owned Ralph execution worker; live authorization and bounded restart sweeps.
use super::{conversation_runtime::Runtime, execution_claim::Error, ralph_runtime::Page};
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
    pub failed_jobs: u64,
    pub publication_failed: u64,
    pub notification_failed: u64,
    pub cursor: Option<String>,
    pub halted_run: Option<String>,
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
            .name("ralph".into())
            .spawn(move || {
                let mut cursor = None;
                let mut sweep_time = None;
                loop {
                    match receiver.try_recv() {
                        Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => (),
                    }
                    let result = sweep_time
                        .clone()
                        .map(Ok)
                        .unwrap_or_else(Timestamp::now_naive_utc)
                        .map_err(|_| Error::Unavailable)
                        .and_then(|now| {
                            sweep_time = Some(now.clone());
                            runtime.evaluate_ralph_page(
                                &identity,
                                &workspace,
                                Page {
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
                            eprintln!("Ralph background worker halted: {error:?}");
                            status.halted = Some(error);
                            return;
                        }
                        Ok(report) => {
                            status.dispatched = status.dispatched.saturating_add(report.dispatched);
                            status.failed_jobs = status
                                .failed_jobs
                                .saturating_add(report.failed.len() as u64);
                            status.publication_failed = status
                                .publication_failed
                                .saturating_add(report.publication_failed);
                            status.notification_failed = status
                                .notification_failed
                                .saturating_add(report.notification_failed);
                            if let Some((run, error)) = report.halted {
                                status.halted_run = Some(run);
                                status.halted = Some(error);
                                return;
                            }
                            cursor = report.next_cursor;
                            status.cursor = cursor.clone();
                            if cursor.is_none() {
                                sweep_time = None;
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
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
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
