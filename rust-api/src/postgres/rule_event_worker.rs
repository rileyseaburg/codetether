//! Runtime-owned recovery for one authenticated producer's durable event pages.
use super::{conversation_runtime::Runtime, execution_claim::Error, rule_events::owner};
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
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub ticks: u64,
    pub resumed_pages: u64,
    pub halted: Option<Error>,
}
struct Pinned<I> {
    inner: Arc<I>,
    tenant: String,
    owner: String,
}
impl<I: IdentityVerifier> IdentityVerifier for Pinned<I> {
    fn verify(&self) -> Result<Object, AccessError> {
        let user = self.inner.verify()?;
        if user.get("tenant_id") != Some(&Value::String(self.tenant.clone()))
            || user.get("user_id") != Some(&Value::String(self.owner.clone()))
        {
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
        workspace: String,
        interval: Duration,
    ) -> Result<Self, Error> {
        if interval < Duration::from_millis(10) || interval > Duration::from_secs(3600) {
            return Err(Error::Invalid);
        }
        let actor = owner(identity.as_ref())?;
        let binding = runtime.authorize_rule_workspace(identity.as_ref(), &workspace)?;
        if !binding.may_write() {
            return Err(Error::Forbidden);
        }
        let identity = Pinned {
            inner: identity,
            tenant: binding.tenant_id().into(),
            owner: actor,
        };
        identity.verify().map_err(|_| Error::Forbidden)?;
        let state = Arc::new(Mutex::new(Status::default()));
        let shared = state.clone();
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("rule-events".into())
            .spawn(move || {
                loop {
                    match receiver.try_recv() {
                        Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => (),
                    }
                    let result = Timestamp::now_naive_utc()
                        .map_err(|_| Error::Unavailable)
                        .and_then(|now| runtime.resume_rule_event(&identity, &workspace, &now));
                    let Ok(mut status) = shared.lock() else {
                        return;
                    };
                    status.ticks = status.ticks.saturating_add(1);
                    match result {
                        Ok(resumed) => {
                            status.resumed_pages =
                                status.resumed_pages.saturating_add(u64::from(resumed))
                        }
                        Err(error) => {
                            eprintln!("Event background worker halted: {error:?}");
                            status.halted = Some(error);
                            return;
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
