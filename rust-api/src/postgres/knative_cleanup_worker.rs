//! Runtime-owned cleanup timer with cancellation between bounded operations.
use super::{execution_claim::Error, knative_cleanup_cycle::Report};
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
    pub discover_legacy: bool,
    pub interval: Duration,
    pub initial_delay: Duration,
    pub idle_age: Duration,
    pub limit: u32,
    pub namespace: String,
}
impl Options {
    pub fn validate(&self) -> Result<(), Error> {
        if self.interval < Duration::from_secs(1)
            || self.interval > Duration::from_secs(86400)
            || self.initial_delay > Duration::from_secs(86400)
            || self.idle_age < Duration::from_secs(60)
            || self.idle_age > Duration::from_secs(365 * 86400)
            || !(1..=64).contains(&self.limit)
        {
            return Err(Error::Invalid);
        }
        crate::knative_worker::Scope {
            namespace: &self.namespace,
            session: "validation",
            tenant: "validation",
            workspace: "validation",
        }
        .service_name()
        .map_err(|_| Error::Invalid)?;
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
    stop: Arc<AtomicBool>,
    wake: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    status: Arc<Mutex<Status>>,
}
impl Worker {
    pub(super) fn start(
        options: &Options,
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
            .name("knative-cleanup".into())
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
                    let halt = matches!(result, Err(Error::Forbidden));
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
            stop,
            wake: Some(sender),
            thread: Some(thread),
            status,
        })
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
    fn options() -> Options {
        Options {
            discover_legacy: false,
            interval: Duration::from_secs(3600),
            initial_delay: Duration::ZERO,
            idle_age: Duration::from_secs(86400),
            limit: 4,
            namespace: "workers".into(),
        }
    }
    #[test]
    fn shutdown_interrupts_initial_wait() {
        let mut o = options();
        o.initial_delay = Duration::from_secs(3600);
        let mut w = Worker::start(&o, |_| panic!("must not run")).unwrap();
        w.shutdown().unwrap();
        assert_eq!(w.status().unwrap().cycles, 0);
    }
    #[test]
    fn denied_authorization_halts_polling() {
        let mut w = Worker::start(&options(), |_| Err(Error::Forbidden)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while w.status().unwrap().cycles == 0 {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        w.shutdown().unwrap();
        assert_eq!(w.status().unwrap().error, Some(Error::Forbidden));
    }
    #[test]
    fn options_are_bounded() {
        let mut o = options();
        o.limit = 65;
        assert!(o.validate().is_err());
        o.limit = 1;
        o.namespace = "../other".into();
        assert!(o.validate().is_err());
    }
}
