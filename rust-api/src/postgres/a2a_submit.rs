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
    let history = if let Some(context) = &request.message.context_id {
        let input = build_input(user, "tasks:read", &resource, &runtime.roles)
            .map_err(|_| Error::Forbidden)?;
        match runtime.opa.evaluate(Rule::Access, &input) {
            Ok(true) => (),
            Ok(false) => return Err(Error::Forbidden),
            Err(_) => return Err(Error::Unavailable),
        }
        Some(context_history(
            &runtime.database,
            binding.tenant_id(),
            binding.id(),
            context,
            |id| {
                let mut resource = resource.clone();
                resource.insert("id".into(), Value::String(id.into()));
                resource.insert("owner_id".into(), Value::Null);
                let input = build_input(user, "tasks:read", &resource, &runtime.roles)
                    .map_err(|_| Error::Forbidden)?;
                match runtime.opa.evaluate(Rule::Access, &input) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(Error::Forbidden),
                    Err(_) => Err(Error::Unavailable),
                }
            },
        )?)
    } else {
        None
    };
    let created =
        submission::prepare(request, &binding, &runtime.routing, now, history.as_deref())?
            .commit(&mut database, |task| {
                runtime.execution_publisher.publish(task)
            })
            .map_err(|e| match e {
                CommitError::Denied => Error::InvalidParams,
                _ => Error::Unavailable,
            })?;
    Ok((project(&created.task)?, created.publication.is_err()))
}

/// A context is the original task ID. Do not accept another tenant/workspace's
/// root or allow a child task ID to silently establish a different context.
fn context_history(
    config: &super::usage::Config,
    tenant: &str,
    workspace: &str,
    context: &str,
    mut authorize: impl FnMut(&str) -> Result<(), Error>,
) -> Result<String, Error> {
    use super::{
        Transaction,
        execution_claim::{command, one, rows},
    };
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)
        .map_err(|_| Error::Unavailable)?;
    let root = one(&mut connection,
        "SELECT jsonb_build_object('id',id) FROM tasks WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 AND COALESCE(a2a_context_id,id)=id FOR SHARE",
        &[Some(context),Some(tenant),Some(workspace)]).map_err(|_| Error::Unavailable)?;
    if root.is_none() {
        return Err(Error::Forbidden);
    }
    authorize(context)?;
    let history = rows(&mut connection,
        "SELECT jsonb_build_object('task_id',id,'prompt',COALESCE(a2a_input_text,prompt),'status',status,'result',result) FROM tasks WHERE tenant_id=$2 AND workspace_id=$3 AND (id=$1 OR a2a_context_id=$1) ORDER BY created_at,id LIMIT 101",
        &[Some(context),Some(tenant),Some(workspace)]).map_err(|_| Error::Unavailable)?;
    if history.len() > 100 {
        return Err(Error::UnsupportedOperation);
    }
    for task in &history {
        let Some(Value::String(id)) = task.get("task_id") else {
            return Err(Error::Unavailable);
        };
        authorize(id)?;
    }
    let value = crate::json::encode(&Value::Array(
        history.into_iter().map(Value::Object).collect(),
    ));
    if value.len() > 512 * 1024 {
        return Err(Error::UnsupportedOperation);
    }
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::Unavailable)?;
    Ok(value)
}
