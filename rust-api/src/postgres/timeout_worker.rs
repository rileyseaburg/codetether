//! Owned per-tenant execution timeout service with interruptible interval waits.
use super::{execution_claim, execution_timeout, usage::Config};
use crate::{execution::store::Publisher, timestamp::Timestamp};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub sweeps: u64,
    pub expired: u64,
    pub failures: u64,
    pub publication_failed: u64,
    pub loop_feedback_failed: u64,
    pub loop_recovered: u64,
    pub orphan_iterations_recovered: u64,
    pub orphan_recovery_failed: u64,
    pub loops_reset: u64,
    pub loop_maintenance_failed: u64,
    pub loop_recovery_failed: u64,
    pub halted_unknown_commit: bool,
    pub halted_authorization: bool,
    pub uncertain_phase: Option<&'static str>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfig,
    Unavailable,
    Panicked,
}
pub struct Worker {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    status: Arc<Mutex<Status>>,
}
impl Worker {
    /// Tenant comes from trusted runtime configuration, never request input.
    /// Publisher must finish promptly; shutdown waits for its in-flight call.
    pub fn start<P: Publisher + Send + 'static>(
        config: Config,
        tenant: String,
        interval: Duration,
        limit: u32,
        publisher: P,
    ) -> Result<Self, Error> {
        Self::start_authorized(config, tenant, interval, limit, publisher, || Ok(()))
    }
    /// Recheck the live grant before each bounded recovery sweep. Failure halts
    /// the worker before database mutation; recovery requires explicit restart.
    pub fn start_authorized<P, F>(
        config: Config,
        tenant: String,
        interval: Duration,
        limit: u32,
        publisher: P,
        authorize: F,
    ) -> Result<Self, Error>
    where
        P: Publisher + Send + 'static,
        F: Fn() -> Result<(), ()> + Send + 'static,
    {
        if tenant.is_empty()
            || tenant.len() > 1024
            || tenant.contains('\0')
            || interval < Duration::from_millis(10)
            || interval > Duration::from_secs(3600)
            || !(1..=100).contains(&limit)
            || !config.endpoint.is_valid()
            || config.user.is_empty()
            || config.database.is_empty()
            || config.timeout.is_zero()
            || config.timeout > Duration::from_secs(60)
        {
            return Err(Error::InvalidConfig);
        }
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = status.clone();
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("execution-timeouts".into())
            .spawn(move || {
                loop {
                    match receiver.try_recv() {
                        Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => (),
                    }
                    if authorize().is_err() {
                        if let Ok(mut status) = shared.lock() {
                            status.halted_authorization = true;
                        }
                        eprintln!("Recovery background worker halted: authorization unavailable or denied");
                        return;
                    }
                    let mut recovery = None;
                    let mut orphans = None;
                    let mut maintenance = None;
                    let mut uncertain_phase = None;
                    let result = Timestamp::now_naive_utc()
                        .map_err(|_| execution_claim::Error::Unavailable)
                        .and_then(|now| {
                            maintenance = Some(super::loop_maintenance::reset_daily(
                                &config, &tenant, &now, limit,
                            ));
                            if matches!(&maintenance, Some(Err(execution_claim::Error::OutcomeUnknown))) {
                                uncertain_phase = Some("daily_reset");
                                return Err(execution_claim::Error::OutcomeUnknown);
                            }
                            orphans = Some(super::loop_maintenance::recover_orphans(
                                &config, &tenant, &now, limit,
                            ));
                            if matches!(&orphans, Some(Err(execution_claim::Error::OutcomeUnknown))) {
                                uncertain_phase = Some("orphan_recovery");
                                return Err(execution_claim::Error::OutcomeUnknown);
                            }
                            recovery = Some(super::loop_completion::reconcile(
                                &config, &tenant, &now, limit,
                            ));
                            if matches!(&recovery, Some(Ok(report)) if report.uncertain) {
                                uncertain_phase = Some("completion_reconciliation");
                                return Err(execution_claim::Error::OutcomeUnknown);
                            }
                            execution_timeout::sweep(&config, &tenant, &now, limit, &publisher)
                        });
                    let Ok(mut status) = shared.lock() else {
                        return;
                    };
                    status.sweeps = status.sweeps.saturating_add(1);
                    match maintenance {
                        Some(Ok(count)) => {
                            status.loops_reset = status.loops_reset.saturating_add(count as u64)
                        }
                        Some(Err(_)) => {
                            status.loop_maintenance_failed =
                                status.loop_maintenance_failed.saturating_add(1)
                        }
                        None => (),
                    }
                    match orphans {
                        Some(Ok(count)) => {
                            status.orphan_iterations_recovered = status
                                .orphan_iterations_recovered
                                .saturating_add(count as u64)
                        }
                        Some(Err(_)) => {
                            status.orphan_recovery_failed =
                                status.orphan_recovery_failed.saturating_add(1)
                        }
                        None => (),
                    }
                    match recovery {
                        Some(Ok(report)) => {
                            status.loop_recovered =
                                status.loop_recovered.saturating_add(report.recorded as u64);
                            status.loop_recovery_failed = status
                                .loop_recovery_failed
                                .saturating_add(report.failed as u64);
                        }
                        Some(Err(_)) => {
                            status.loop_recovery_failed =
                                status.loop_recovery_failed.saturating_add(1)
                        }
                        None => (),
                    }

                    match result {
                        Ok(report) => {
                            status.expired = status.expired.saturating_add(report.expired as u64);
                            status.loop_feedback_failed = status
                                .loop_feedback_failed
                                .saturating_add(report.loop_feedback_failed as u64);
                            status.publication_failed = status
                                .publication_failed
                                .saturating_add(report.publication_failed as u64);
                            if report.uncertain_feedback {
                                status.halted_unknown_commit = true;
                                status.uncertain_phase = Some("timeout_feedback");
                                eprintln!("Recovery background worker halted: uncertain timeout feedback commit");
                                return;
                            }
                        }
                        Err(error) => {
                            status.failures = status.failures.saturating_add(1);
                            if error == execution_claim::Error::OutcomeUnknown {
                                status.halted_unknown_commit = true;
                                status.uncertain_phase = Some(uncertain_phase.unwrap_or("execution_timeout"));
                                eprintln!("Recovery background worker halted: uncertain {} commit", status.uncertain_phase.unwrap());
                                return;
                            }
                        }
                    }
                    drop(status);
                    match receiver.recv_timeout(interval) {
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        _ => return,
                    }
                }
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
            status,
        })
    }
    pub fn status(&self) -> Result<Status, Error> {
        self.status
            .lock()
            .map(|value| *value)
            .map_err(|_| Error::Unavailable)
    }
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub fn shutdown(&mut self) -> Result<(), Error> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| Error::Panicked)?;
        }
        Ok(())
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
