//! Periodic cleanup of exited children owned by a local agent registry.
use super::agent_registry::Registry;
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub polls: u64,
    pub reaped: u64,
    pub failures: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidInterval,
    Unavailable,
    Panicked,
}
pub struct Monitor {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    status: Arc<Mutex<Status>>,
}
impl Monitor {
    pub fn start(registry: &Arc<Registry>, interval: Duration) -> Result<Self, Error> {
        if interval < Duration::from_millis(10) || interval > Duration::from_secs(60) {
            return Err(Error::InvalidInterval);
        }
        let registry = Arc::downgrade(registry);
        let status = Arc::new(Mutex::new(Status::default()));
        let report = status.clone();
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("agent-process-monitor".into())
            .spawn(move || {
                loop {
                    let Some(registry) = registry.upgrade() else {
                        return;
                    };
                    let result = registry.reap_exited();
                    drop(registry);
                    if let Ok(mut status) = report.lock() {
                        status.polls = status.polls.saturating_add(1);
                        match result {
                            Ok(rows) => {
                                for row in rows {
                                    if row.result.is_ok() {
                                        status.reaped = status.reaped.saturating_add(1);
                                    } else {
                                        status.failures = status.failures.saturating_add(1);
                                    }
                                }
                            }
                            Err(_) => status.failures = status.failures.saturating_add(1),
                        }
                    }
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
            .map(|status| *status)
            .map_err(|_| Error::Unavailable)
    }
    /// Interrupt the interval wait and join. An in-flight database cleanup still
    /// finishes under its configured timeout; shutdown does not retry failures.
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
impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shutdown_interrupts_long_interval_and_invalid_intervals_do_not_start() {
        let registry = Arc::new(Registry::default());
        assert!(matches!(
            Monitor::start(&registry, Duration::ZERO),
            Err(Error::InvalidInterval)
        ));
        assert!(matches!(
            Monitor::start(&registry, Duration::from_secs(61)),
            Err(Error::InvalidInterval)
        ));
        let mut monitor = Monitor::start(&registry, Duration::from_secs(60)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while monitor.status().unwrap().polls == 0 {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let before = std::time::Instant::now();
        monitor.shutdown().unwrap();
        assert!(before.elapsed() < Duration::from_secs(2));
        monitor.shutdown().unwrap();
        assert_eq!(Arc::strong_count(&registry), 1);
        assert_eq!(monitor.status().unwrap().failures, 0);
    }
}
