//! Runtime-owned reset-mail polling with a pinned, live SPIFFE principal.
pub mod config;
use super::{
    execution_claim::Error,
    loop_http::Services,
    password_reset_delivery::{self, Outcome},
    usage,
};
use crate::{
    json::{Object, Value},
    notifications::password_reset::Sender,
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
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
    pub batch_size: u32,
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub ticks: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub superseded: u64,
    pub uncertain: u64,
    pub halted: Option<Error>,
}
pub struct Worker {
    stop: Arc<AtomicBool>,
    wake: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<Status>>,
}
fn principal(user: &Object) -> Option<Object> {
    if !matches!(user.get("user_id"),Some(Value::String(id)) if !id.is_empty())
        || user.get("auth_source") != Some(&Value::String("spiffe".into()))
        || !matches!(user.get("spiffe_id"),Some(Value::String(s)) if s.starts_with("spiffe://"))
    {
        return None;
    }
    Some(
        ["user_id", "spiffe_id", "tenant_id", "auth_source"]
            .into_iter()
            .map(|key| {
                (
                    key.to_owned(),
                    user.get(key).cloned().unwrap_or(Value::Null),
                )
            })
            .collect(),
    )
}
fn deliver(
    services: Services<'_>,
    identity: &impl IdentityVerifier,
    pinned: &Object,
    sender: &Sender,
    stop: &AtomicBool,
) -> Result<Outcome, Error> {
    password_reset_delivery::deliver_one(services.database, sender, |scope| {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let Ok(user) = identity.verify() else {
            return false;
        };
        if principal(&user).as_ref() != Some(pinned) {
            return false;
        }
        let mut resource = sender.policy_resource();
        resource.insert("tenant_id".into(), Value::Null);
        resource.insert(
            "type".into(),
            Value::String("password_reset_delivery".into()),
        );
        if let Some(scope) = scope {
            resource.insert("id".into(), Value::String(scope.delivery.clone()));
            resource.insert("owner_id".into(), Value::String(scope.user.clone()));
            if let Some(tenant) = &scope.tenant {
                resource.insert("tenant_id".into(), Value::String(tenant.clone()));
            }
        }
        let Ok(input) = build_input(&user, "email:write", &resource, services.roles) else {
            return false;
        };
        services.opa.evaluate(Rule::Access, &input).unwrap_or(false)
    })
}
impl Worker {
    pub fn start<I: IdentityVerifier + Send + Sync + 'static>(
        database: usage::Config,
        opa: Opa,
        roles: RoleConfig,
        identity: Arc<I>,
        sender: Sender,
        options: Options,
    ) -> Result<Self, Error> {
        if !(1..=25).contains(&options.batch_size)
            || options.interval < Duration::from_millis(10)
            || options.interval > Duration::from_secs(3600)
        {
            return Err(Error::Invalid);
        }
        let pinned =
            principal(&identity.verify().map_err(|_| Error::Forbidden)?).ok_or(Error::Forbidden)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let state = Arc::new(Mutex::new(Status::default()));
        let shared = state.clone();
        let (wake, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("reset-email".into())
            .spawn(move || {
                loop {
                    if stopping.load(Ordering::SeqCst) {
                        return;
                    }
                    for _ in 0..options.batch_size {
                        let result = deliver(
                            Services {
                                database: &database,
                                opa: &opa,
                                roles: &roles,
                            },
                            identity.as_ref(),
                            &pinned,
                            &sender,
                            &stopping,
                        );
                        let Ok(mut state) = shared.lock() else {
                            return;
                        };
                        match result {
                            Ok(Outcome::Idle) => break,
                            Ok(Outcome::Accepted) => {
                                state.accepted = state.accepted.saturating_add(1)
                            }
                            Ok(Outcome::Rejected) => {
                                state.rejected = state.rejected.saturating_add(1)
                            }
                            Ok(Outcome::Superseded) => {
                                state.superseded = state.superseded.saturating_add(1)
                            }
                            Err(Error::OutcomeUnknown) => {
                                state.uncertain = state.uncertain.saturating_add(1);
                                break;
                            }
                            Err(error) => {
                                state.halted = Some(error);
                                return;
                            }
                        }
                        if stopping.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                    if let Ok(mut state) = shared.lock() {
                        state.ticks = state.ticks.saturating_add(1);
                    } else {
                        return;
                    }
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
