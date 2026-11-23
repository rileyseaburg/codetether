//! Runtime-owned loop workers and shared committed-task notifications.
use super::{
    conversation_runtime::Runtime, conversations::Database, execution_claim::Error, loop_worker,
};
use crate::{
    conversations::resume_notify,
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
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
    events: BTreeMap<String,super::rule_event_worker::Worker>,
    password_reset: Option<super::password_reset_worker::Worker>,
    tenant_reconciliation: Option<super::signup_runtime::worker::Worker>,
    ralph: BTreeMap<String,super::ralph_worker::Worker>,
    reapers:BTreeMap<String,super::reaper_worker::Worker>,
    knative_cleanup: Option<super::knative_cleanup_worker::Worker>,
    marketing: Option<super::marketing_worker::Worker>,
    billing: Option<super::billing_worker::Worker>,
    funnel: Option<super::funnel_worker::Worker>,
    cron_reconcile: BTreeMap<String, super::cron_reconcile_worker::Worker>,
    cronjobs: BTreeMap<String, super::cronjob_worker::Worker>,
    cron: BTreeMap<String, super::cron_worker::Worker>,
    entries: BTreeMap<String, Service>,
    health_rules: BTreeMap<String, super::health_rule_worker::Worker>,
    health: BTreeMap<String, super::health_worker::Worker>,
    maintenance: BTreeMap<String, super::timeout_worker::Worker>,
}
pub struct Status {
    pub execution: loop_worker::Status,
    pub delivery: Delivery,
}
impl Services {
    pub fn event_status(&self,workspace:&str)->Result<Option<super::rule_event_worker::Status>,Error>{self.events.get(workspace).map(|w|w.status()).transpose()}
    pub fn stop_events(&mut self,workspace:&str)->Result<(),Error>{if let Some(mut worker)=self.events.remove(workspace){worker.shutdown()?;}Ok(())}

    pub fn password_reset_running(&self)->bool{self.password_reset.as_ref().is_some_and(|worker|worker.is_running())}
    pub fn password_reset_status(&self)->Result<Option<super::password_reset_worker::Status>,Error>{self.password_reset.as_ref().map(|w|w.status()).transpose()}
    pub fn stop_password_reset(&mut self)->Result<(),Error>{if let Some(mut worker)=self.password_reset.take(){worker.shutdown()?;}Ok(())}
    pub fn tenant_reconciliation_status(&self)->Result<Option<super::signup_runtime::worker::Status>,Error>{self.tenant_reconciliation.as_ref().map(|w|w.status()).transpose()}
    pub fn stop_tenant_reconciliation(&mut self)->Result<(),Error>{if let Some(mut worker)=self.tenant_reconciliation.take(){worker.shutdown()?;}Ok(())}

    pub fn ralph_running(&self,workspace:&str)->bool{self.ralph.get(workspace).is_some_and(|w|w.is_running()&&w.status().is_ok_and(|s|s.halted.is_none()))}
    pub fn ralph_status(&self,workspace:&str)->Result<Option<super::ralph_worker::Status>,Error>{self.ralph.get(workspace).map(|w|w.status()).transpose()}
    pub fn stop_ralph(&mut self,workspace:&str)->Result<Option<super::ralph_worker::Status>,Error>{let Some(mut worker)=self.ralph.remove(workspace)else{return Ok(None)};worker.shutdown()?;worker.status().map(Some)}
    pub fn reaper_health(&self,tenant:&str)->Result<Option<Object>,Error>{self.reapers.get(tenant).map(|w|w.health()).transpose()}
    pub fn stop_reaper(&mut self,tenant:&str)->Result<(),Error>{if let Some(mut w)=self.reapers.remove(tenant){w.shutdown()?;}Ok(())}

    pub fn cleanup_status(&self)->Result<Option<super::knative_cleanup_worker::Status>,Error>{self.knative_cleanup.as_ref().map(|w|w.status()).transpose()}
    pub fn stop_cleanup(&mut self)->Result<(),Error>{if let Some(mut w)=self.knative_cleanup.take(){w.shutdown()?;}Ok(())}

    pub fn marketing_health(&self)->Option<Object>{self.marketing.as_ref().map(|w|w.health())}
    pub fn marketing_status(&self)->Result<Option<super::marketing_worker::Status>,Error>{self.marketing.as_ref().map(|w|w.status()).transpose()}
    pub fn stop_marketing(&mut self)->Result<Option<super::marketing_worker::Status>,Error>{let Some(mut worker)=self.marketing.take() else{return Ok(None)};worker.shutdown()?;worker.status().map(Some)}
    pub fn billing_status(&self)->Result<Option<super::billing_worker::Status>,Error>{self.billing.as_ref().map(|w|w.status()).transpose()}
    pub fn stop_billing(&mut self)->Result<Option<super::billing_worker::Status>,Error>{let Some(mut worker)=self.billing.take() else{return Ok(None)};worker.shutdown()?;worker.status().map(Some)}

    pub fn funnel_status(&self) -> Result<Option<super::funnel_worker::Status>,Error> {
        self.funnel.as_ref().map(|w|w.status()).transpose()
    }
    pub fn stop_funnel(&mut self) -> Result<Option<super::funnel_worker::Status>,Error> {
        let Some(mut worker)=self.funnel.take() else {return Ok(None);};
        worker.shutdown()?;worker.status().map(Some)
    }

    pub(super) fn tracked_workspaces(&self) -> Vec<String> {
        self.cron.keys().chain(self.entries.keys()).chain(self.events.keys()).cloned().collect()
    }
    /// Only pass workspaces whose current ownership has been verified for tenant.
    pub fn proactive_health(&self, tenant: &str, workspaces: &[String]) -> Object {
        let health_rules = self.health_rules.get(tenant).is_some_and(|w| w.is_running());
        let events = workspaces.iter().any(|id|self.events.get(id).is_some_and(|w|w.is_running()));
        let cron = workspaces.iter().any(|id| self.cron.get(id).is_some_and(|w| w.is_running()));
        let loops = workspaces.iter().any(|id| self.entries.get(id).is_some_and(|s| s.worker.is_running()));
        let health = health_rules || self.health.get(tenant).is_some_and(|w| w.is_running());
        let mut result = Object::new();
        for (name,running) in [("rule_engine",cron || health_rules || events),("health_monitor",health),("perpetual_loops",loops)] {
            result.insert(name.into(),Value::Object(Object::from([("running".into(),Value::Bool(running))])));
        }
        for name in ["marketing_automation","conversion_tracker","marketing_orchestrator"] {
            result.insert(name.into(),Value::Object(Object::from([
                ("running".into(),Value::Bool(false)),
                ("available".into(),Value::Bool(false)),
                ("reason".into(),Value::String("native_service_not_started".into())),
            ])));
        }
        if let Some(worker)=&self.marketing { result.insert("marketing_automation".into(),Value::Object(worker.health())); }
        result
    }
    pub fn cron_reconcile_status(&self, tenant: &str) -> Result<Option<super::cron_reconcile_worker::Status>, Error> {
        self.cron_reconcile.get(tenant).map(|w| w.status()).transpose()
    }
    pub fn stop_cron_reconcile(&mut self, tenant: &str) -> Result<Option<super::cron_reconcile_worker::Status>, Error> {
        let Some(mut worker) = self.cron_reconcile.remove(tenant) else { return Ok(None); };
        worker.shutdown()?;
        worker.status().map(Some)
    }
    pub fn cronjob_status(&self, workspace: &str) -> Result<Option<super::cronjob_worker::Status>, Error> {
        self.cronjobs.get(workspace).map(|w| w.status()).transpose()
    }
    pub fn stop_cronjobs(&mut self, workspace: &str) -> Result<Option<super::cronjob_worker::Status>, Error> {
        let Some(mut worker) = self.cronjobs.remove(workspace) else { return Ok(None); };
        worker.shutdown()?;
        worker.status().map(Some)
    }
    pub fn cron_status(&self, workspace: &str) -> Result<Option<super::cron_worker::Status>, Error> {
        self.cron.get(workspace).map(|w| w.status()).transpose()
    }
    pub fn stop_cron(&mut self, workspace: &str) -> Result<Option<super::cron_worker::Status>, Error> {
        let Some(mut worker) = self.cron.remove(workspace) else { return Ok(None); };
        worker.shutdown()?;
        worker.status().map(Some)
    }
    pub fn health_rule_status(
        &self,
        tenant: &str,
    ) -> Result<Option<super::health_rule_worker::Status>, Error> {
        self.health_rules
            .get(tenant)
            .map(|w| w.status())
            .transpose()
    }
    pub fn stop_health_rules(
        &mut self,
        tenant: &str,
    ) -> Result<Option<super::health_rule_worker::Status>, Error> {
        let Some(mut worker) = self.health_rules.remove(tenant) else {
            return Ok(None);
        };
        worker.shutdown()?;
        worker.status().map(Some)
    }

    pub fn health_status(
        &self,
        tenant: &str,
    ) -> Result<Option<super::health_worker::Status>, Error> {
        self.health
            .get(tenant)
            .map(|worker| worker.status())
            .transpose()
    }
    pub fn stop_health(
        &mut self,
        tenant: &str,
    ) -> Result<Option<super::health_worker::Status>, Error> {
        let Some(mut worker) = self.health.remove(tenant) else {
            return Ok(None);
        };
        worker.shutdown()?;
        worker.status().map(Some)
    }

    pub fn maintenance_status(
        &self,
        tenant: &str,
    ) -> Result<Option<super::timeout_worker::Status>, Error> {
        self.maintenance
            .get(tenant)
            .map(|worker| worker.status().map_err(|_| Error::Unavailable))
            .transpose()
    }
    pub fn stop_maintenance(
        &mut self,
        tenant: &str,
    ) -> Result<Option<super::timeout_worker::Status>, Error> {
        let Some(mut worker) = self.maintenance.remove(tenant) else {
            return Ok(None);
        };
        worker.shutdown().map_err(|_| Error::Unavailable)?;
        worker.status().map(Some).map_err(|_| Error::Unavailable)
    }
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
        let mut failed = self.stop_password_reset().is_err();
        for (_,mut worker) in std::mem::take(&mut self.events){failed |= worker.shutdown().is_err();}
        failed |= self.stop_tenant_reconciliation().is_err();
        if let Some(mut worker)=self.marketing.take(){failed |= worker.shutdown().is_err();}
        if let Some(mut worker)=self.billing.take(){failed |= worker.shutdown().is_err();}
        if let Some(mut worker)=self.funnel.take() {failed |= worker.shutdown().is_err();}
        for (_, mut worker) in std::mem::take(&mut self.cron_reconcile) { failed |= worker.shutdown().is_err(); }
        for (_, mut worker) in std::mem::take(&mut self.ralph) { failed |= worker.shutdown().is_err(); }
        for (_, mut worker) in std::mem::take(&mut self.cronjobs) {
            failed |= worker.shutdown().is_err();
        }
        for (_, mut worker) in std::mem::take(&mut self.cron) {
            failed |= worker.shutdown().is_err();
        }
        for (_, mut worker) in std::mem::take(&mut self.health_rules) {
            failed |= worker.shutdown().is_err();
        }
        for (_, mut entry) in std::mem::take(&mut self.entries) {
            failed |= entry.worker.shutdown().is_err();
        }
        for (_, mut worker) in std::mem::take(&mut self.health) {
            failed |= worker.shutdown().is_err();
        }
        for (_, mut worker) in std::mem::take(&mut self.maintenance) {
            failed |= worker.shutdown().is_err();
        }
        if failed {
            Err(Error::Unavailable)
        } else {
            Ok(())
        }
    }
}
// Worker::drop joins threads when the runtime-owned services are dropped.

impl<A> Runtime<A> {
    pub fn start_marketing_worker<I:IdentityVerifier+Send+Sync+'static,E:crate::marketing::Executor+Send+'static>(&mut self,identity:Arc<I>,options:super::marketing_worker::Options,executor:E)->Result<(),Error>{
        if self.loops.marketing.is_some(){return Err(Error::Conflict);}
        let context=Runtime {signup:None,tenant_billing:None,billing_portal:None,execution_publisher:self.execution_publisher.clone(),loops:Default::default(),mcp:None,authentication:(),database:self.database.clone(),opa:self.opa.clone(),roles:self.roles.clone(),workers:self.workers.clone(),routing:self.routing.clone(),local_bearer:None,local_runtime:None};
        self.loops.marketing=Some(super::marketing_worker::Worker::start(context,identity,options,executor)?);Ok(())
    }

    pub fn start_billing_worker<I:IdentityVerifier+Send+Sync+'static>(&mut self,identity:Arc<I>,options:super::billing_worker::Options,stripe:crate::http::client::LocalClient,cluster:Option<crate::http::client::LocalClient>,marketing:Option<crate::http::client::LocalClient>)->Result<(),Error>{
        if self.loops.billing.is_some(){return Err(Error::Conflict);}
        let context=Runtime {signup:None,tenant_billing:None,billing_portal:None,execution_publisher:self.execution_publisher.clone(),loops:Default::default(),mcp:None,authentication:(),database:self.database.clone(),opa:self.opa.clone(),roles:self.roles.clone(),workers:self.workers.clone(),routing:self.routing.clone(),local_bearer:None,local_runtime:None};
        self.loops.billing=Some(super::billing_worker::Worker::start(context,identity,options,stripe,cluster,marketing)?);Ok(())
    }

    pub fn start_funnel_worker<I,F>(&mut self,identity:Arc<I>,options:super::funnel_worker::Options,fetch:F)->Result<(),Error>
    where I:IdentityVerifier+Send+Sync+'static,F:FnMut()->Result<super::funnel_snapshot::Report,Error>+Send+'static {
        options.validate()?;
        if self.loops.funnel.is_some(){return Err(Error::Conflict);}
        let context=Runtime {
            signup:None,tenant_billing:None,billing_portal:None,execution_publisher:self.execution_publisher.clone(),loops:Default::default(),mcp:None,authentication:(),
            database:self.database.clone(),opa:self.opa.clone(),roles:self.roles.clone(),workers:self.workers.clone(),routing:self.routing.clone(),
            local_bearer:None,local_runtime:None,
        };
        self.loops.funnel=Some(super::funnel_worker::Worker::start(context,identity,options,fetch)?);
        Ok(())
    }

    /// Own one live-authorized cluster reconciliation worker per tenant.
    pub fn start_cron_reconcile_worker<I, C>(&mut self, identity: Arc<I>, options: super::cron_reconcile_worker::Options, cluster: C) -> Result<(), Error>
    where I: IdentityVerifier + Send + Sync + 'static, C: crate::cron::Cluster + Send + 'static {
        options.validate()?;
        if options.backend.active(true, cluster.ready()) != Ok(crate::cron::Driver::Knative) { return Err(Error::Unavailable); }
        let (tenant, _) = super::queue_runs::authorize(identity.as_ref(), &super::loop_http::Services {
            database:&self.database,opa:&self.opa,roles:&self.roles,
        }, "cronjobs:write").map_err(|r| if r.status==503 {Error::Unavailable}else{Error::Forbidden})?;
        if self.loops.cron_reconcile.contains_key(&tenant) { return Err(Error::Conflict); }
        let context = Runtime {
            signup:None,tenant_billing:None,billing_portal:None,execution_publisher:self.execution_publisher.clone(),loops:Default::default(),mcp:None,authentication:(),
            database:self.database.clone(),opa:self.opa.clone(),roles:self.roles.clone(),workers:self.workers.clone(),
            routing:self.routing.clone(),local_bearer:None,local_runtime:None,
        };
        let worker = super::cron_reconcile_worker::Worker::start(context,identity,tenant.clone(),options,cluster)?;
        self.loops.cron_reconcile.insert(tenant,worker);
        Ok(())
    }
    /// Start one bounded cronjob poller per workspace. The verifier is called on
    /// every page; status/stop retain the cursor and uncertain attempt IDs.
    pub fn start_ralph_worker<I: IdentityVerifier + Send + Sync + 'static>(
        &mut self, identity: Arc<I>, workspace: &str, options: super::ralph_worker::Options,
    ) -> Result<(), Error> {
        options.validate()?;
        super::queue_runs::authorize(identity.as_ref(), &super::loop_http::Services {
            database: &self.database, opa: &self.opa, roles: &self.roles,
        }, "ralph:write").map_err(|r| if r.status == 503 { Error::Unavailable } else { Error::Forbidden })?;
        let binding = self.authorize_rule_workspace(identity.as_ref(), workspace)?;
        if self.loops.ralph.contains_key(workspace) { return Err(Error::Conflict); }
        let context = Runtime {
            signup:None,tenant_billing:None,billing_portal:None,execution_publisher: self.execution_publisher.clone(),
            loops: Default::default(), mcp: None, authentication: (),
            database: self.database.clone(), opa: self.opa.clone(), roles: self.roles.clone(),
            workers: self.workers.clone(), routing: self.routing.clone(),
            local_bearer: None, local_runtime: None,
        };
        let worker = super::ralph_worker::Worker::start(context, identity,
            binding.tenant_id().into(), workspace.into(), options)?;
        self.loops.ralph.insert(workspace.into(), worker);
        Ok(())
    }
    pub fn start_cronjob_worker<I: IdentityVerifier + Send + Sync + 'static>(
        &mut self, identity: Arc<I>, workspace: &str, options: super::cronjob_worker::Options,
    ) -> Result<(), Error> {
        options.validate()?;
        super::queue_runs::authorize(identity.as_ref(), &super::loop_http::Services {
            database: &self.database, opa: &self.opa, roles: &self.roles,
        }, "cronjobs:write").map_err(|r| if r.status == 503 { Error::Unavailable } else { Error::Forbidden })?;
        let binding = self.authorize_rule_workspace(identity.as_ref(), workspace)?;
        if self.loops.cronjobs.contains_key(workspace) { return Err(Error::Conflict); }
        let context = Runtime {
            signup:None,tenant_billing:None,billing_portal:None,execution_publisher: self.execution_publisher.clone(),
            loops: Default::default(), mcp: None, authentication: (),
            database: self.database.clone(), opa: self.opa.clone(), roles: self.roles.clone(),
            workers: self.workers.clone(), routing: self.routing.clone(),
            local_bearer: None, local_runtime: None,
        };
        let worker = super::cronjob_worker::Worker::start(context, identity,
            binding.tenant_id().into(), workspace.into(), options)?;
        self.loops.cronjobs.insert(workspace.into(), worker);
        Ok(())
    }
    /// Start one bounded cron poller per workspace. The verifier is called on
    /// every page; status/stop retain the cursor and uncertain attempt IDs.
    pub fn start_cron_worker<I: IdentityVerifier + Send + Sync + 'static>(
        &mut self, identity: Arc<I>, workspace: &str, options: super::cron_worker::Options,
    ) -> Result<(), Error> {
        options.validate()?;
        let binding = self.authorize_rule_workspace(identity.as_ref(), workspace)?;
        if self.loops.cron.contains_key(workspace) { return Err(Error::Conflict); }
        let context = Runtime {
            signup:None,tenant_billing:None,billing_portal:None,execution_publisher: self.execution_publisher.clone(),
            loops: Default::default(), mcp: None, authentication: (),
            database: self.database.clone(), opa: self.opa.clone(), roles: self.roles.clone(),
            workers: self.workers.clone(), routing: self.routing.clone(),
            local_bearer: None, local_runtime: None,
        };
        let worker = super::cron_worker::Worker::start(context, identity,
            binding.tenant_id().into(), workspace.into(), options)?;
        self.loops.cron.insert(workspace.into(), worker);
        Ok(())
    }
    /// Start an owned pipeline using a live verifier; changed/expired credentials
    /// halt it. Pending pages are in-memory and returned by status/stop.
    pub fn start_health_rule_worker<I, F, E>(
        &mut self,
        identity: Arc<I>,
        options: super::health_rule_worker::Options,
        publish: F,
    ) -> Result<(), Error>
    where
        I: IdentityVerifier + Send + Sync + 'static,
        F: Fn(&super::health_queue::Event) -> Result<(), E> + Send + 'static,
    {
        let now = crate::timestamp::Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        let tenant = self.authorize_health_scope(identity.as_ref(), &options.sweep(&now))?;
        if self.loops.health.contains_key(&tenant) || self.loops.health_rules.contains_key(&tenant)
        {
            return Err(Error::Conflict);
        }
        let context = Runtime {
            signup:None,tenant_billing:None,billing_portal:None,execution_publisher: self.execution_publisher.clone(),
            loops: Default::default(),
            mcp: None,
            authentication: (),
            database: self.database.clone(),
            opa: self.opa.clone(),
            roles: self.roles.clone(),
            workers: self.workers.clone(),
            routing: self.routing.clone(),
            local_bearer: None,
            local_runtime: None,
        };
        let worker = super::health_rule_worker::Worker::start(
            context,
            identity,
            tenant.clone(),
            options,
            publish,
        )?;
        self.loops.health_rules.insert(tenant, worker);
        Ok(())
    }

    /// Authorize a persistent tenant task-queue health monitor. Stop on grant
    /// revocation. The caller supplies event delivery (for example Event::publish
    /// through the existing Redis broker), not a tenant override.
    pub fn start_health_worker<F, E>(
        &mut self,
        identity: &impl IdentityVerifier,
        interval: std::time::Duration,
        limit: u32,
        publish: F,
    ) -> Result<(), Error>
    where
        F: Fn(&super::health_queue::Event) -> Result<(), E> + Send + 'static,
    {
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        let tenant = match user.get("tenant_id") {
            Some(Value::String(s)) if !s.is_empty() => s,
            _ => return Err(Error::Forbidden),
        };
        let resource = Object::from([("tenant_id".into(), Value::String(tenant.clone()))]);
        for permission in ["automation:write", "proactive:write"] {
            let input = build_input(&user, permission, &resource, &self.roles)
                .map_err(|_| Error::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => (),
                Ok(false) => return Err(Error::Forbidden),
                Err(_) => return Err(Error::Unavailable),
            }
        }
        if self.loops.health.contains_key(tenant) || self.loops.health_rules.contains_key(tenant) {
            return Err(Error::Conflict);
        }
        let worker = super::health_worker::Worker::start(
            self.database.clone(),
            tenant.clone(),
            interval,
            limit,
            publish,
        )?;
        self.loops.health.insert(tenant.clone(), worker);
        Ok(())
    }

    /// Start tenant-wide recovery, rechecking identity, tenant and OPA on every sweep.
    pub fn start_tenant_maintenance<I: IdentityVerifier + Send + Sync + 'static>(
        &mut self,
        identity: Arc<I>,
        interval: std::time::Duration,
        limit: u32,
    ) -> Result<(), Error> {
        let tenant = maintenance_tenant(identity.as_ref(), &self.opa, &self.roles)?;
        if self.loops.maintenance.contains_key(&tenant) {
            return Err(Error::Conflict);
        }
        let publisher = self.execution_publisher.clone();
        let opa = self.opa.clone();
        let roles = self.roles.clone();
        let pinned = tenant.clone();
        let worker = super::timeout_worker::Worker::start_authorized(
            self.database.clone(), tenant.clone(), interval, limit,
            move |task: &crate::execution::AgentTask| publisher.publish(task),
            move || {
                let current = maintenance_tenant(identity.as_ref(), &opa, &roles).map_err(|_| ())?;
                if current == pinned { Ok(()) } else { Err(()) }
            },
        ).map_err(|error| match error {
            super::timeout_worker::Error::InvalidConfig => Error::Invalid,
            _ => Error::Unavailable,
        })?;
        self.loops.maintenance.insert(tenant, worker);
        Ok(())
    }

    /// Startup/control-plane API, not an HTTP endpoint. The supplied verifier
    /// rechecks scheduling permission before every page. Task delivery also
    /// rechecks durable workspace ownership.
    pub fn start_loop_worker<I: IdentityVerifier + Send + Sync + 'static>(
        &mut self,
        identity: Arc<I>,
        workspace: &str,
        options: loop_worker::Options,
    ) -> Result<(), Error> {
        let binding = self.authorize_rule_workspace(identity.as_ref(), workspace)?;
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
            let notified = Database::from_config(&config)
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
        let authorization = Runtime {
            signup:None,tenant_billing:None,billing_portal:None,execution_publisher: self.execution_publisher.clone(),
            loops: Default::default(), mcp: None, authentication: (),
            database: self.database.clone(), opa: self.opa.clone(), roles: self.roles.clone(),
            workers: self.workers.clone(), routing: self.routing.clone(),
            local_bearer: None, local_runtime: None,
        };
        let pinned = binding.clone();
        let worker = loop_worker::Worker::start_authorized(
            self.database.clone(),
            self.routing.clone(),
            binding,
            options,
            publish,
            move || {
                let current = authorization.authorize_rule_workspace(identity.as_ref(), pinned.id())?;
                if current.tenant_id() != pinned.tenant_id() || current.path() != pinned.path()
                    || !current.may_write() {
                    return Err(Error::Forbidden);
                }
                Ok(())
            },
        )?;
        self.loops
            .entries
            .insert(workspace.into(), Service { worker, delivery });
        Ok(())
    }
}

fn maintenance_tenant(
    identity: &impl IdentityVerifier,
    opa: &crate::policy::Opa,
    roles: &crate::policy::input::RoleConfig,
) -> Result<String, Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let tenant = match user.get("tenant_id") {
        Some(Value::String(tenant)) if !tenant.is_empty() => tenant,
        _ => return Err(Error::Forbidden),
    };
    let resource = Object::from([("tenant_id".into(), Value::String(tenant.clone()))]);
    for permission in ["automation:write", "tasks:write"] {
        let input = build_input(&user, permission, &resource, roles).map_err(|_| Error::Forbidden)?;
        match opa.evaluate(Rule::Access, &input) {
            Ok(true) => (),
            Ok(false) => return Err(Error::Forbidden),
            Err(_) => return Err(Error::Unavailable),
        }
    }
    Ok(tenant.clone())
}

impl<A> Runtime<A> {
 pub fn start_cleanup_worker<I:IdentityVerifier+Send+Sync+'static>(&mut self,identity:Arc<I>,options:super::knative_cleanup_worker::Options,gateway:crate::http::client::LocalClient)->Result<(),Error>{
  if self.loops.knative_cleanup.is_some(){return Err(Error::Conflict);}
  options.validate()?;
  let database=self.database.clone();let opa=self.opa.clone();let roles=self.roles.clone();
  let services=super::loop_http::Services{database:&database,opa:&opa,roles:&roles};
  let owner=super::queue_runs::authorize(identity.as_ref(),&services,"admin:access").map_err(|_|Error::Forbidden)?;
  let discover=options.discover_legacy;
  let namespace=options.namespace.clone();let idle_age=options.idle_age;let limit=options.limit;
  self.loops.knative_cleanup=Some(super::knative_cleanup_worker::Worker::start(&options,move|stop|{
   let check=||!stop.load(std::sync::atomic::Ordering::Acquire)&&super::queue_runs::authorize(identity.as_ref(),&super::loop_http::Services{database:&database,opa:&opa,roles:&roles},"admin:access").ok().as_ref()==Some(&owner);
   let epoch=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_|Error::Unavailable)?.checked_sub(idle_age).ok_or(Error::Invalid)?;
   let cutoff=crate::timestamp::Timestamp::from_epoch_seconds(epoch.as_secs_f64()).map_err(|_|Error::Invalid)?;
   let mut report=super::knative_cleanup_cycle::run(&database,&gateway,super::knative_cleanup_cycle::Options{tenant:&owner.0,namespace:&namespace,idle_before:&cutoff,limit},check)?;
   if discover {
    let scan=super::knative_cleanup_discovery::run(&database,&gateway,&owner.0,&namespace,&cutoff,limit,check)?;
    report.discovered=scan.observed;report.adopted=scan.adopted;report.failed+=scan.failed;
    let references=super::knative_cleanup_discovery::database_references(&database,&gateway,&owner.0,&namespace,&cutoff,limit,check)?;
    report.discovered+=references.observed;report.adopted+=references.adopted;report.failed+=references.failed;
   }
   Ok(report)
  })?);Ok(())
 }
}

impl<A> Runtime<A> {
 pub fn start_reaper_worker<I:IdentityVerifier+Send+Sync+'static>(&mut self,identity:Arc<I>,options:super::reaper_worker::Options)->Result<(),Error>{
  options.validate()?;
  let owner=super::queue_runs::authorize(identity.as_ref(),&super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},"tasks:write").map_err(|_|Error::Forbidden)?;
  if self.loops.reapers.contains_key(&owner.0){return Err(Error::Conflict);}
  let context=Runtime{signup:None,tenant_billing:None,billing_portal:None,execution_publisher:self.execution_publisher.clone(),loops:Default::default(),mcp:None,authentication:(),database:self.database.clone(),opa:self.opa.clone(),roles:self.roles.clone(),workers:self.workers.clone(),routing:self.routing.clone(),local_bearer:None,local_runtime:None};
  let tenant=owner.0.clone();let recovery=options.recovery.clone();
  let worker=super::reaper_worker::Worker::start(options,move|stop|{
   let check=||!stop.load(std::sync::atomic::Ordering::Acquire)&&super::queue_runs::authorize(identity.as_ref(),&super::loop_http::Services{database:&context.database,opa:&context.opa,roles:&context.roles},"tasks:write").ok().as_ref()==Some(&owner);
   let now=crate::timestamp::Timestamp::now_naive_utc().map_err(|_|Error::Unavailable)?;
   super::stuck_recovery::sweep(&context,&owner.0,&now,&recovery,check)
  })?;
  self.loops.reapers.insert(tenant,worker);Ok(())
 }
}

impl<A> Runtime<A> {
    pub fn start_password_reset<I:IdentityVerifier+Send+Sync+'static>(&mut self,identity:Arc<I>,sender:crate::notifications::password_reset::Sender,options:super::password_reset_worker::Options)->Result<(),Error>{
        if self.loops.password_reset.is_some(){return Err(Error::Conflict);}
        self.loops.password_reset=Some(super::password_reset_worker::Worker::start(self.database.clone(),self.opa.clone(),self.roles.clone(),identity,sender,options)?);
        Ok(())
    }
    pub fn start_tenant_reconciliation<I:IdentityVerifier+Send+Sync+'static>(&mut self,identity:Arc<I>,options:super::signup_runtime::worker::Options)->Result<(),Error>{
        if self.loops.tenant_reconciliation.is_some(){return Err(Error::Conflict);}
        let settings=self.signup.clone().ok_or(Error::Invalid)?;
        let worker=super::signup_runtime::worker::Worker::start(settings,self.database.clone(),self.opa.clone(),self.roles.clone(),identity,options)?;
        self.loops.tenant_reconciliation=Some(worker);
        Ok(())
    }
}

impl<A> Runtime<A> {
    pub fn start_event_worker<I:IdentityVerifier+Send+Sync+'static>(&mut self,identity:Arc<I>,workspace:String,interval:std::time::Duration)->Result<(),Error>{
        if self.loops.events.contains_key(&workspace){return Err(Error::Conflict)}
        let context=Runtime {signup:None,tenant_billing:None,billing_portal:None,execution_publisher:self.execution_publisher.clone(),loops:Default::default(),mcp:None,authentication:(),database:self.database.clone(),opa:self.opa.clone(),roles:self.roles.clone(),workers:self.workers.clone(),routing:self.routing.clone(),local_bearer:None,local_runtime:None};
        let worker=super::rule_event_worker::Worker::start(context,identity,workspace.clone(),interval)?;
        self.loops.events.insert(workspace,worker);
        Ok(())
    }
}
