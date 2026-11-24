//! Runtime credential and OPA checks for trusted Forgejo publication jobs.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    forgejo_transcript::{self, Binding, Error},
};
use crate::{
    http::Request,
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
use std::net::SocketAddr;

impl<A: Authenticate> Runtime<A> {
    /// The binding, address and Forgejo credential come from trusted integration
    /// configuration. `credential` carries the service's signed authentication.
    /// Credentials and both permissions are rechecked before each remote call.
    pub fn publish_forgejo_transcript(
        &self,
        binding: &Binding<'_>,
        address: SocketAddr,
        token: &str,
        credential: &Request,
    ) -> Result<usize, Error> {
        self.publish_forgejo_task(binding, address, token, credential, false)
    }
    /// A trusted standalone-task binding may also publish terminal lifecycle.
    pub fn publish_forgejo_task(
        &self,
        binding: &Binding<'_>,
        address: SocketAddr,
        token: &str,
        credential: &Request,
        terminal_lifecycle: bool,
    ) -> Result<usize, Error> {
        let initial = verified(self, credential, binding.tenant)?;
        let subject = initial.get("user_id").cloned().ok_or(Error::Forbidden)?;
        forgejo_transcript::publish_http_with_lifecycle(
            &self.database,
            binding,
            address,
            token,
            terminal_lifecycle,
            |action, resource| {
                let user = verified(self, credential, binding.tenant)?;
                if user.get("user_id") != Some(&subject) {
                    return Err(Error::Forbidden);
                }
                let input = build_input(&user, action, resource, &self.roles)
                    .map_err(|_| Error::Forbidden)?;
                match self.opa.evaluate(Rule::Access, &input) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(Error::Forbidden),
                    Err(_) => Err(Error::Unavailable),
                }
            },
        )
    }
    /// Publish the configured issue comment with a pinned, freshly verified identity.
    pub fn publish_forgejo_terminal(
        &self,
        destination: &super::forgejo_terminal::Destination<'_>,
        token: &str,
        credential: &Request,
    ) -> Result<Option<u64>, super::execution_claim::Error> {
        use super::execution_claim::Error as E;
        let tenant = destination.binding.tenant;
        let initial = verified(self, credential, tenant).map_err(|_| E::Forbidden)?;
        let subject = initial.get("user_id").cloned().ok_or(E::Forbidden)?;
        super::forgejo_terminal::publish(&self.database, destination, token, |task| {
            let user = verified(self, credential, tenant).map_err(|_| E::Forbidden)?;
            if user.get("user_id") != Some(&subject) {
                return Err(E::Forbidden);
            }
            let mut resource = task.clone();
            resource.insert("type".into(), Value::String("task".into()));
            let input = build_input(&user, "tasks:write", &resource, &self.roles)
                .map_err(|_| E::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => Ok(()),
                Ok(false) => Err(E::Forbidden),
                Err(_) => Err(E::Unavailable),
            }
        })
    }
    pub fn publish_temporal_terminal(
        &self,
        destination: &super::temporal_signals::Destination<'_>,
        task_id: &str,
        token: &str,
        credential: &Request,
    ) -> Result<bool, super::execution_claim::Error> {
        use super::execution_claim::Error as E;
        let initial = verified(self, credential, destination.tenant).map_err(|_| E::Forbidden)?;
        let subject = initial.get("user_id").cloned().ok_or(E::Forbidden)?;
        super::temporal_signals::publish(&self.database, destination, task_id, token, |task| {
            let user = verified(self, credential, destination.tenant).map_err(|_| E::Forbidden)?;
            if user.get("user_id") != Some(&subject) {
                return Err(E::Forbidden);
            }
            let mut resource = task.clone();
            resource.insert("type".into(), Value::String("task".into()));
            let input = build_input(&user, "tasks:write", &resource, &self.roles)
                .map_err(|_| E::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => Ok(()),
                Ok(false) => Err(E::Forbidden),
                Err(_) => Err(E::Unavailable),
            }
        })
    }
    pub fn control_forgejo_workflow(
        &self,
        destination: &super::temporal_signals::Destination<'_>,
        task_id: &str,
        control: &crate::forgejo::control::Control,
        token: &str,
        credential: &Request,
    ) -> Result<(), super::execution_claim::Error> {
        use super::execution_claim::Error as E;
        let initial = verified(self, credential, destination.tenant).map_err(|_| E::Forbidden)?;
        let subject = initial.get("user_id").cloned().ok_or(E::Forbidden)?;
        super::forgejo_controls::deliver(
            &self.database,
            destination,
            task_id,
            control,
            token,
            |task| {
                let user =
                    verified(self, credential, destination.tenant).map_err(|_| E::Forbidden)?;
                if user.get("user_id") != Some(&subject) {
                    return Err(E::Forbidden);
                }
                let mut resource = task.clone();
                resource.insert("type".into(), Value::String("task".into()));
                let input = build_input(&user, "tasks:write", &resource, &self.roles)
                    .map_err(|_| E::Forbidden)?;
                match self.opa.evaluate(Rule::Access, &input) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(E::Forbidden),
                    Err(_) => Err(E::Unavailable),
                }
            },
        )
    }
}
pub(super) fn verified<A: Authenticate>(
    runtime: &Runtime<A>,
    credential: &Request,
    tenant: &str,
) -> Result<Object, Error> {
    let identity = runtime
        .authentication
        .authenticate(credential)
        .map_err(|_| Error::Forbidden)?;
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    if user.get("tenant_id") != Some(&Value::String(tenant.into()))
        || !matches!(user.get("user_id"), Some(Value::String(id)) if !id.is_empty())
    {
        return Err(Error::Forbidden);
    }
    Ok(user)
}
