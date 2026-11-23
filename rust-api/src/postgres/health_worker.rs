//! Owned task-queue health monitor with interruptible shutdown.
use super::{
    execution_claim::Error,
    health_queue::{self, Event},
    usage::Config,
};
use crate::timestamp::Timestamp;
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
#[derive(Clone, Copy, Debug, Default)]
pub struct Status {
    pub sweeps: u64,
    pub healthy: u64,
    pub degraded: u64,
    pub failed: u64,
    pub errors: u64,
    pub publication_failed: u64,
    pub halted_unknown_commit: bool,
}
pub struct Worker {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    status: Arc<Mutex<Status>>,
}
impl Worker {
    /// Publisher must return promptly: shutdown joins its in-flight invocation.
    pub fn start<F, E>(
        config: Config,
        tenant: String,
        interval: Duration,
        limit: u32,
        publish: F,
    ) -> Result<Self, Error>
    where
        F: Fn(&Event) -> Result<(), E> + Send + 'static,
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
            return Err(Error::Invalid);
        }
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = status.clone();
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("queue-health".into())
            .spawn(move || {
                loop {
                    match receiver.try_recv() {
                        Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => (),
                    }
                    let result = Timestamp::now_naive_utc()
                        .map_err(|_| Error::Unavailable)
                        .and_then(|now| {
                            health_queue::sweep(&config, &tenant, &now, limit, &publish)
                        });
                    let Ok(mut state) = shared.lock() else {
                        return;
                    };
                    state.sweeps = state.sweeps.saturating_add(1);
                    match result {
                        Ok(report) => {
                            state.healthy = state.healthy.saturating_add(report.healthy as u64);
                            state.degraded = state.degraded.saturating_add(report.degraded as u64);
                            state.failed = state.failed.saturating_add(report.failed as u64);
                            state.publication_failed = state
                                .publication_failed
                                .saturating_add(report.publication_failed as u64);
                        }
                        Err(Error::OutcomeUnknown) => {
                            state.errors = state.errors.saturating_add(1);
                            state.halted_unknown_commit = true;
                            return;
                        }
                        Err(_) => state.errors = state.errors.saturating_add(1),
                    }
                    drop(state);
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
    pub(super) fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|thread| !thread.is_finished())
    }
    pub fn status(&self) -> Result<Status, Error> {
        self.status
            .lock()
            .map(|s| *s)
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
