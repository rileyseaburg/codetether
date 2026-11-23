//! Runtime-owned loop workers and shared committed-task notifications.
use super::{
    conversation_runtime::Runtime, conversations::Database, execution_claim::Error, loop_worker,
};
use crate::{
    conversations::{access, resume_notify},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::rpc::tasks::AccessError,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, Debug, Default)]
pub struct Delivery {
    pub workers_notified: u64,
    pub notification_failed: u64,
}
struct Service {
    worker: loop_worker::Worker,
    delivery: Arc<Mutex<Delivery>>,
}
#[derive(Default)]
pub struct Services {
    entries: BTreeMap<String, Service>,
}
pub struct Status {
    pub execution: loop_worker::Status,
    pub delivery: Delivery,
}
impl Services {
    pub fn status(&self, workspace: &str) -> Result<Option<Status>, Error> {
        self.entries
            .get(workspace)
            .map(|entry| {
                Ok(Status {
                    execution: entry.worker.status()?,
                    delivery: *entry.delivery.lock().map_err(|_| Error::Unavailable)?,
                })
            })
            .transpose()
    }
    pub fn stop(&mut self, workspace: &str) -> Result<Option<Status>, Error> {
        let Some(mut entry) = self.entries.remove(workspace) else {
            return Ok(None);
        };
        entry.worker.shutdown()?;
        Ok(Some(Status {
            execution: entry.worker.status()?,
            delivery: *entry.delivery.lock().map_err(|_| Error::Unavailable)?,
        }))
    }
    pub fn shutdown(&mut self) -> Result<(), Error> {
        let mut failed = false;
        for (_, mut entry) in std::mem::take(&mut self.entries) {
            failed |= entry.worker.shutdown().is_err();
        }
        if failed {
            Err(Error::Unavailable)
        } else {
            Ok(())
        }
    }
}
// Worker::drop joins threads when the runtime-owned services are dropped.

struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}

impl<A> Runtime<A> {
    /// Startup/control-plane API, not an HTTP endpoint. The supplied verifier
    /// authorizes persistent scheduling; callers must stop it when that grant
    /// is revoked. Task delivery rechecks durable workspace ownership.
    pub fn start_loop_worker(
        &mut self,
        identity: &impl IdentityVerifier,
        workspace: &str,
        options: loop_worker::Options,
    ) -> Result<(), Error> {
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        let tenant = match user.get("tenant_id") {
            Some(Value::String(tenant)) if !tenant.is_empty() => tenant,
            _ => return Err(Error::Forbidden),
        };
        let input = build_input(
            &user,
            "tasks:write",
            &Object::from([("tenant_id".into(), Value::String(tenant.clone()))]),
            &self.roles,
        )
        .map_err(|_| Error::Forbidden)?;
        match self.opa.evaluate(Rule::Access, &input) {
            Ok(true) => (),
            Ok(false) => return Err(Error::Forbidden),
            Err(_) => return Err(Error::Unavailable),
        }
        let config = &self.database;
        let database = Database::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| Error::Unavailable)?;
        let binding = access::authorize_workspace(
            workspace,
            &Verified(user),
            &database,
            &self.opa,
            &self.roles,
        )
        .map_err(|e| match e {
            access::Error::Unavailable => Error::Unavailable,
            _ => Error::Forbidden,
        })?;
        if self.loops.entries.contains_key(workspace) {
            return Err(Error::Conflict);
        }
        let binding = Arc::new(binding);
        let target = binding.clone();
        let config = self.database.clone();
        let registry = self.workers.clone();
        let publisher = self.execution_publisher.clone();
        let delivery = Arc::new(Mutex::new(Delivery::default()));
        let counters = delivery.clone();
        let publish = move |task: &crate::execution::AgentTask| {
            let notified = Database::connect(
                &config.socket,
                &config.user,
                &config.database,
                config.timeout,
            )
            .map_err(|_| ())
            .and_then(|database| {
                let profiles = |tenant: &str, slug: &str| database.worker_profile(tenant, slug);
                let owns = |tenant: &str, worker: &str, workspace: &str| {
                    database
                        .worker_owns(tenant, worker, workspace)
                        .map_err(|_| ())
                };
                resume_notify::Notifier {
                    registry: &registry,
                    profiles: &profiles,
                    owns: &owns,
                }
                .publish_task(&target, task)
                .map_err(|_| ())
            });
            if let Ok(mut counters) = counters.lock() {
                match notified {
                    Ok(workers) => {
                        counters.workers_notified = counters
                            .workers_notified
                            .saturating_add(workers.len() as u64)
                    }
                    Err(()) => {
                        counters.notification_failed =
                            counters.notification_failed.saturating_add(1)
                    }
                }
            }
            // Generic event publication still runs if notification failed.
            publisher.publish(task)
        };
        let worker = loop_worker::Worker::start(
            self.database.clone(),
            self.routing.clone(),
            binding,
            options,
            publish,
        )?;
        self.loops
            .entries
            .insert(workspace.into(), Service { worker, delivery });
        Ok(())
    }
}
