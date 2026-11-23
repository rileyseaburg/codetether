//! A2A requests share the authenticated PostgreSQL execution repository.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution::Database,
};
use crate::{
    execution::store::Store,
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    protocol::{
        rpc::tasks::AccessError,
        v1::{
            access::RequestPolicy,
            dispatch::{self, Error},
            execution_services::{ExecutionServices, access_error},
            rpc_call::Call,
        },
    },
    timestamp::Timestamp,
};
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
pub fn handle<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    now: &Timestamp,
) -> Response {
    let call = match Call::parse(request) {
        Ok(call) => call,
        Err(response) => return response,
    };
    let identity = match runtime
        .authentication
        .authenticate(request)
        .and_then(|identity| identity.verify())
    {
        Ok(identity) => Verified(identity),
        Err(error) => return failure(call.id, access_error(error)),
    };
    let Some(Value::String(tenant)) = identity
        .0
        .get("tenant_id")
        .filter(|v| matches!(v, Value::String(s) if !s.is_empty()))
    else {
        return failure(call.id, Error::Forbidden);
    };
    let database = match Database::from_config(&runtime.database) {
        Ok(database) => database,
        Err(_) => return failure(call.id, Error::Unavailable),
    };
    let publish = |task: &crate::execution::AgentTask| runtime.execution_publisher.publish(task);
    let store = match Store::new(database, tenant, publish) {
        Ok(store) => store,
        Err(_) => return failure(call.id, Error::Unavailable),
    };
    let access = RequestPolicy::new(&identity, &store, &runtime.opa, &runtime.roles);
    let mut authorize =
        |_: &Request, method: &str, tenant: Option<&str>| access.authorize(method, tenant);
    let failed = std::cell::Cell::new(0_u64);
    let mut submit = |input: &crate::protocol::v1::SendMessageRequest| {
        let (task, publication_failed) = super::a2a_submit::send(runtime, &identity.0, input, now)?;
        if publication_failed {
            failed.set(failed.get() + 1);
        }
        Ok(crate::protocol::v1::dispatch::Sent::Task(task))
    };
    let mut services = ExecutionServices {
        submit: &mut submit,
        repository: &store,
        access: &access,
        now,
        authorize_request: &mut authorize,
    };
    let mut response = dispatch::handle_call(request, &mut services, call);
    if store.publication_status().failed + failed.get() > 0 {
        response.headers.push((
            "X-CodeTether-Publication-Errors".into(),
            (store.publication_status().failed + failed.get()).to_string(),
        ));
    }
    response
}
fn failure(id: Value, error: Error) -> Response {
    let (status, code, message) = match error {
        Error::Unauthorized => (401, -32000, "Authentication required"),
        Error::Forbidden => (403, -32000, "Access denied"),
        _ => (503, -32603, "Service unavailable"),
    };
    dispatch::failure(id, status, code, message)
}
