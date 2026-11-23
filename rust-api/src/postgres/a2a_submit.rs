//! Authorize A2A submission using the same workspace ownership and OPA rules.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    conversations::Database,
};
use crate::{
    conversations::{access, message_write::CommitError},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::{
        rpc::tasks::AccessError,
        v1::{SendMessageRequest, Task, dispatch::Error, execution_services::project, submission},
    },
    timestamp::Timestamp,
};
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
pub fn send<A: Authenticate>(
    runtime: &Runtime<A>,
    user: &Object,
    request: &SendMessageRequest,
    now: &Timestamp,
) -> Result<(Task, bool), Error> {
    let workspace = submission::workspace(request)?;
    let identity = Verified(user.clone());
    let mut database = Database::from_config(&runtime.database).map_err(|_| Error::Unavailable)?;
    let binding = access::authorize_workspace(
        workspace,
        &identity,
        &database,
        &runtime.opa,
        &runtime.roles,
    )
    .map_err(|e| match e {
        access::Error::Unauthenticated => Error::Unauthorized,
        access::Error::Forbidden | access::Error::NotFound => Error::Forbidden,
        access::Error::Unavailable => Error::Unavailable,
    })?;
    let resource = Object::from([
        ("type".into(), Value::String("task".into())),
        (
            "tenant_id".into(),
            Value::String(binding.tenant_id().into()),
        ),
        ("workspace_id".into(), Value::String(binding.id().into())),
    ]);
    let input = build_input(user, "tasks:write", &resource, &runtime.roles)
        .map_err(|_| Error::Forbidden)?;
    match runtime.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Err(Error::Forbidden),
        Err(_) => return Err(Error::Unavailable),
    }
    let budget = super::finops_guard::check(&runtime.database, binding.tenant_id(), now)
        .map_err(|_| Error::Unavailable)?;
    if budget.get("allowed") != Some(&Value::Bool(true)) {
        return Err(Error::Forbidden);
    }
    let created = submission::prepare(request, &binding, &runtime.routing, now)?
        .commit(&mut database, |task| {
            runtime.execution_publisher.publish(task)
        })
        .map_err(|e| match e {
            CommitError::Denied => Error::InvalidParams,
            _ => Error::Unavailable,
        })?;
    Ok((project(&created.task)?, created.publication.is_err()))
}
