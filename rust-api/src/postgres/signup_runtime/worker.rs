//! Owned reconciliation polling using a live SPIFFE identity verifier.
use super::Settings;
use crate::postgres::{
    execution_claim::Error, loop_http::Services, tenant_instance_reconcile, usage,
};
use crate::{
    json::{Object, Value},
    policy::{Opa, access::IdentityVerifier, input::RoleConfig},
    protocol::rpc::tasks::AccessError,
};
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
    pub page_size: u32,
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub ticks: u64,
    pub reconciled: u64,
    pub failed: u64,
    pub cursor: Option<String>,
    pub halted: Option<Error>,
}
struct Pinned<I> {
    identity: Arc<I>,
    spiffe: Value,
    tenant: Option<Value>,
    stop: Arc<AtomicBool>,
}
impl<I: IdentityVerifier> IdentityVerifier for Pinned<I> {
    fn verify(&self) -> Result<Object, AccessError> {
        if self.stop.load(Ordering::SeqCst) {
            return Err(AccessError::Forbidden);
        }
        let user = self.identity.verify()?;
        if user.get("auth_source") != Some(&Value::String("spiffe".into()))
            || user.get("spiffe_id") != Some(&self.spiffe)
            || user.get("tenant_id").cloned() != self.tenant
        {
            return Err(AccessError::Forbidden);
        }
        Ok(user)
    }
}
pub struct Worker {
    stop: Arc<AtomicBool>,
    wake: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<Status>>,
}
impl Worker {
    /// The runtime owns this handle and must keep it alive. Dropping it stops
    /// polling and joins the thread. No user bearer or fabricated system role
    /// substitutes for the caller's current verified SPIFFE workload identity.
    pub fn start<I: IdentityVerifier + Send + Sync + 'static>(
        settings: Arc<Settings>,
        database: usage::Config,
        opa: Opa,
        roles: RoleConfig,
        identity: Arc<I>,
        options: Options,
    ) -> Result<Self, Error> {
        if settings.instance.is_none()
            || !(1..=25).contains(&options.page_size)
            || options.interval < Duration::from_millis(10)
            || options.interval > Duration::from_secs(3600)
        {
            return Err(Error::Invalid);
        }
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        if user.get("auth_source") != Some(&Value::String("spiffe".into())) {
            return Err(Error::Forbidden);
        }
        let Some(Value::String(spiffe)) = user.get("spiffe_id") else {
            return Err(Error::Forbidden);
        };
        if !spiffe.starts_with("spiffe://") {
            return Err(Error::Forbidden);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let principal = Pinned {
            identity,
            spiffe: Value::String(spiffe.clone()),
            tenant: user.get("tenant_id").cloned(),
            stop: stop.clone(),
        };
        let state = Arc::new(Mutex::new(Status::default()));
        let shared = state.clone();
        let stopped = stop.clone();
        let (wake, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("tenant-reconcile".into())
            .spawn(move || {
                let mut cursor = None;
                loop {
                    if stopped.load(Ordering::SeqCst) {
                        return;
                    }
                    let instance = settings
                        .instance
                        .as_ref()
                        .expect("validated instance settings")
                        .borrow();
                    let result = tenant_instance_reconcile::authorized_page(
                        Services {
                            database: &database,
                            opa: &opa,
                            roles: &roles,
                        },
                        &principal,
                        instance,
                        cursor.as_deref(),
                        options.page_size,
                    );
                    if stopped.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(mut status) = shared.lock() else {
                        return;
                    };
                    status.ticks = status.ticks.saturating_add(1);
                    match result {
                        Err(error) => {
                            status.halted = Some(error);
                            return;
                        }
                        Ok(report) => {
                            for entry in report.entries {
                                if entry.result.is_ok() {
                                    status.reconciled = status.reconciled.saturating_add(1);
                                } else {
                                    status.failed = status.failed.saturating_add(1);
                                }
                            }
                            cursor = report.next;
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
            stop,
            wake: Some(wake),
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
        self.stop.store(true, Ordering::SeqCst);
        if let Some(wake) = self.wake.take() {
            let _ = wake.send(());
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

#[cfg(test)]
mod tests {
    use super::*;
    struct Identity(Mutex<Object>);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(self.0.lock().unwrap().clone())
        }
    }
    #[test]
    fn pins_workload_and_tenant_and_checks_shutdown_on_every_verification() {
        let identity = Arc::new(Identity(Mutex::new(Object::from([
            (
                "user_id".into(),
                Value::String("spiffe://example.test/controller".into()),
            ),
            (
                "spiffe_id".into(),
                Value::String("spiffe://example.test/controller".into()),
            ),
            ("auth_source".into(), Value::String("spiffe".into())),
            ("tenant_id".into(), Value::String("tenant-1".into())),
        ]))));
        let stop = Arc::new(AtomicBool::new(false));
        let pinned = Pinned {
            identity: identity.clone(),
            spiffe: Value::String("spiffe://example.test/controller".into()),
            tenant: Some(Value::String("tenant-1".into())),
            stop: stop.clone(),
        };
        assert!(pinned.verify().is_ok());
        for (key, replacement) in [
            ("spiffe_id", "spiffe://example.test/other"),
            ("tenant_id", "tenant-2"),
            ("auth_source", "keycloak"),
        ] {
            let original = identity.0.lock().unwrap().get(key).unwrap().clone();
            identity
                .0
                .lock()
                .unwrap()
                .insert(key.into(), Value::String(replacement.into()));
            assert!(matches!(pinned.verify(), Err(AccessError::Forbidden)));
            identity.0.lock().unwrap().insert(key.into(), original);
        }
        stop.store(true, Ordering::SeqCst);
        assert!(matches!(pinned.verify(), Err(AccessError::Forbidden)));
    }
}
