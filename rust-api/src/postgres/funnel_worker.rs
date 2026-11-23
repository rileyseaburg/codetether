//! Runtime-owned, live-authorized global marketing report snapshots.
use super::{
    conversation_runtime::Runtime,
    execution_claim::Error,
    funnel_snapshot::{self, Report},
};
use crate::{
    ids::Uuid,
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

pub struct Options {
    pub interval: Duration,
    pub initial_delay: Duration,
}
impl Options {
    pub(super) fn validate(&self) -> Result<(), Error> {
        if self.interval < Duration::from_millis(10)
            || self.interval > Duration::from_secs(86400)
            || self.initial_delay > Duration::from_secs(86400)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub ticks: u64,
    pub saved: u64,
    pub errors: u64,
    pub last_snapshot: Option<String>,
    pub halted: Option<Error>,
    pub uncertain_snapshot: Option<String>,
}
pub struct Worker {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<Status>>,
}
pub(super) fn authorize(
    runtime: &Runtime<()>,
    identity: &impl IdentityVerifier,
) -> Result<(), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let resource = Object::from([
        ("tenant_id".into(), Value::Null),
        ("type".into(), Value::String("funnel_snapshot".into())),
    ]);
    let input = build_input(&user, "admin:access", &resource, &runtime.roles)
        .map_err(|_| Error::Forbidden)?;
    match runtime.opa.evaluate(Rule::Access, &input) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::Forbidden),
        Err(_) => Err(Error::Unavailable),
    }
}
impl Worker {
    pub(super) fn start<I, F>(
        runtime: Runtime<()>,
        identity: Arc<I>,
        options: Options,
        mut fetch: F,
    ) -> Result<Self, Error>
    where
        I: IdentityVerifier + Send + Sync + 'static,
        F: FnMut() -> Result<Report, Error> + Send + 'static,
    {
        options.validate()?;
        authorize(&runtime, identity.as_ref())?;
        let state = Arc::new(Mutex::new(Status::default()));
        let shared = state.clone();
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("funnel-snapshots".into())
            .spawn(move || {
                if !options.initial_delay.is_zero()
                    && !matches!(
                        receiver.recv_timeout(options.initial_delay),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    )
                {
                    return;
                }
                loop {
                    if !matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                        return;
                    }
                    // Access revocation or unavailable policy stops the worker.
                    if let Err(e) = authorize(&runtime, identity.as_ref()) {
                        eprintln!("Funnel snapshot worker halted: {e:?}");
                        if let Ok(mut s) = shared.lock() {
                            s.halted = Some(e);
                        }
                        return;
                    }
                    let mut snapshot_id = None;
                    let mut authorization_failed = false;
                    let result = (|| {
                        let report = fetch()?;
                        // The fetch may have taken time; recheck before persisting.
                        if let Err(e) = authorize(&runtime, identity.as_ref()) {
                            authorization_failed = true;
                            return Err(e);
                        }
                        let id = Uuid::generate()
                            .map_err(|_| Error::Unavailable)?
                            .hyphenated();
                        snapshot_id = Some(id.clone());
                        let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
                        funnel_snapshot::persist(&runtime.database, &id, &report, &now)
                    })();
                    let Ok(mut s) = shared.lock() else {
                        return;
                    };
                    s.ticks = s.ticks.saturating_add(1);
                    match result {
                        Ok(()) => {
                            s.saved = s.saved.saturating_add(1);
                            s.last_snapshot = snapshot_id;
                        }
                        Err(e) => {
                            s.errors = s.errors.saturating_add(1);
                            if authorization_failed || e == Error::OutcomeUnknown {
                                eprintln!("Funnel snapshot worker halted: {e:?}");
                                s.halted = Some(e);
                                if e == Error::OutcomeUnknown {
                                    s.uncertain_snapshot = snapshot_id;
                                }
                                return;
                            }
                        }
                    }
                    drop(s);
                    if !matches!(
                        receiver.recv_timeout(options.interval),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        return;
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
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
    pub fn shutdown(&mut self) -> Result<(), Error> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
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
