//! Runtime-owned task reaper with cancellation between bounded operations.
use super::{execution_claim::Error, stuck_recovery::Report};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
pub struct Options {
    pub interval: Duration,
    pub initial_delay: Duration,
    pub recovery: super::stuck_recovery::Options,
}
impl Options {
    pub fn validate(&self) -> Result<(), Error> {
        if self.interval < Duration::from_secs(1)
            || self.interval > Duration::from_secs(86400)
            || self.initial_delay > Duration::from_secs(86400)
            || !(1..=604800).contains(&self.recovery.timeout)
            || !(1..=100).contains(&self.recovery.max_attempts)
            || !(1..=100).contains(&self.recovery.limit)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub cycles: u64,
    pub last: Option<Report>,
    pub error: Option<Error>,
}
pub struct Worker {
    options: Options,
    stop: Arc<AtomicBool>,
    wake: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    status: Arc<Mutex<Status>>,
}
impl Worker {
    pub(super) fn start(
        options: Options,
        mut cycle: impl FnMut(&AtomicBool) -> Result<Report, Error> + Send + 'static,
    ) -> Result<Self, Error> {
        options.validate()?;
        let interval = options.interval;
        let delay = options.initial_delay;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let status = Arc::new(Mutex::new(Status::default()));
        let state = status.clone();
        let (sender, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("task-reaper".into())
            .spawn(move || {
                if !delay.is_zero()
                    && !matches!(
                        receiver.recv_timeout(delay),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    )
                {
                    return;
                }
                while !flag.load(Ordering::Acquire) {
                    let result = cycle(&flag);
                    let halt = matches!(result, Err(Error::Forbidden | Error::OutcomeUnknown))
                        || result.as_ref().is_ok_and(|r| r.halted);
                    if let Ok(mut s) = state.lock() {
                        s.cycles = s.cycles.saturating_add(1);
                        match result {
                            Ok(r) => {
                                s.last = Some(r);
                                s.error = None;
                            }
                            Err(e) => s.error = Some(e),
                        }
                    } else {
                        return;
                    }
                    if halt
                        || !matches!(
                            receiver.recv_timeout(interval),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        )
                    {
                        return;
                    }
                }
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            options,
            stop,
            wake: Some(sender),
            thread: Some(thread),
            status,
        })
    }
    pub fn health(&self) -> Result<crate::json::Object, Error> {
        use crate::json::{Object, Value};
        let status = self.status()?;
        let running = self.thread.as_ref().is_some_and(|t| !t.is_finished());
        let error = status.error.is_some() || status.last.as_ref().is_some_and(|r| !r.success);
        Ok(Object::from([
            (
                "status".into(),
                Value::String(
                    if error {
                        "error"
                    } else if running {
                        "healthy"
                    } else {
                        "not_running"
                    }
                    .into(),
                ),
            ),
            ("running".into(), Value::Bool(running)),
            ("active".into(), Value::Bool(running && !error)),
            ("cycles".into(), status.cycles.into()),
            (
                "stuck_timeout_seconds".into(),
                (self.options.recovery.timeout as u64).into(),
            ),
            (
                "interval_seconds".into(),
                self.options.interval.as_secs().into(),
            ),
            (
                "max_attempts".into(),
                (self.options.recovery.max_attempts as u64).into(),
            ),
            (
                "last_run".into(),
                status.last.map_or(Value::Null, |r| Value::Object(r.stats)),
            ),
            (
                "error".into(),
                status
                    .error
                    .map_or(Value::Null, |e| Value::String(format!("{e:?}"))),
            ),
        ]))
    }
    pub fn status(&self) -> Result<Status, Error> {
        self.status
            .lock()
            .map(|s| s.clone())
            .map_err(|_| Error::Unavailable)
    }
    pub fn shutdown(&mut self) -> Result<(), Error> {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.wake.take() {
            let _ = w.send(());
        }
        if let Some(t) = self.thread.take() {
            t.join().map_err(|_| Error::Unavailable)?;
        }
        Ok(())
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(delay: u64) -> Options {
        Options {
            interval: Duration::from_secs(3600),
            initial_delay: Duration::from_secs(delay),
            recovery: Default::default(),
        }
    }
    #[test]
    fn shutdown_interrupts_initial_delay() {
        let mut worker = Worker::start(options(3600), |_| panic!("must not execute")).unwrap();
        assert_eq!(
            worker.health().unwrap()["active"],
            crate::json::Value::Bool(true)
        );
        worker.shutdown().unwrap();
        assert_eq!(worker.status().unwrap().cycles, 0);
        assert_eq!(
            worker.health().unwrap()["active"],
            crate::json::Value::Bool(false)
        );
    }
    #[test]
    fn authorization_loss_halts_the_worker() {
        let mut worker = Worker::start(options(0), |_| Err(Error::Forbidden)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !worker.thread.as_ref().unwrap().is_finished() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(worker.status().unwrap().cycles, 1);
        assert_eq!(worker.status().unwrap().error, Some(Error::Forbidden));
        assert_eq!(
            worker.health().unwrap()["active"],
            crate::json::Value::Bool(false)
        );
        worker.shutdown().unwrap();
    }
    #[test]
    fn uncertain_report_is_retained_and_stops_polling() {
        let mut worker = Worker::start(options(0), |_| {
            Ok(Report {
                stats: Default::default(),
                uncertain: true,
                halted: true,
                success: false,
            })
        })
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !worker.thread.as_ref().unwrap().is_finished() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(worker.status().unwrap().last.unwrap().uncertain);
        assert_eq!(worker.status().unwrap().cycles, 1);
        assert_eq!(
            worker.health().unwrap()["status"],
            crate::json::Value::String("error".into())
        );
        worker.shutdown().unwrap();
    }
}
