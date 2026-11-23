//! Owned, live-authorized tenant CronJob reconciliation.
use super::{
    conversation_runtime::Runtime,
    cronjob_reconcile::{Page, reconcile_page},
    execution_claim::Error,
    loop_http::Services,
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
    pub backend: crate::cron::Runtime,
    pub config: crate::cron::Config,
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
    pub reconciled: u64,
    pub failed_jobs: u64,
    pub cursor: Option<String>,
    pub halted_job: Option<String>,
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
    pub(super) fn start<
        I: IdentityVerifier + Send + Sync + 'static,
        C: crate::cron::Cluster + Send + 'static,
    >(
        runtime: Runtime<()>,
        identity: Arc<I>,
        tenant: String,
        options: Options,
        mut cluster: C,
    ) -> Result<Self, Error> {
        options.validate()?;
        let identity = Pinned { identity, tenant };
        let state = Arc::new(Mutex::new(Status::default()));
        let shared = state.clone();
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("cron-reconcile".into())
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
                            reconcile_page(
                                Services {
                                    database: &runtime.database,
                                    opa: &runtime.opa,
                                    roles: &runtime.roles,
                                },
                                &identity,
                                Page {
                                    backend: &options.backend,
                                    config: &options.config,
                                    now: &now,
                                    after: cursor.as_deref(),
                                    limit: options.page_size,
                                },
                                &mut cluster,
                            )
                        });
                    let Ok(mut status) = shared.lock() else {
                        return;
                    };
                    status.ticks = status.ticks.saturating_add(1);
                    match result {
                        Err(error) => {
                            eprintln!("Cron reconciliation worker halted: {error:?}");
                            status.halted = Some(error);
                            return;
                        }
                        Ok(report) => {
                            status.reconciled = status
                                .reconciled
                                .saturating_add(report.reconciled.len() as u64);
                            status.failed_jobs = status
                                .failed_jobs
                                .saturating_add(report.failed.len() as u64);
                            if let Some((job, error)) = report.halted {
                                status.halted_job = Some(job);
                                status.halted = Some(error);
                                return;
                            }
                            cursor = report.next_cursor;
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
