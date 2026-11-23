//! A2A subscriptions retain the real credential and recheck current authority.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution::Database,
};
use crate::{
    execution::{repository::Repository, store::Store},
    http::{Outgoing, Request},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    protocol::{
        rpc::tasks::{AccessError, TaskAccess},
        v1::{
            GetTaskRequest, Task, WireModel,
            access::RequestPolicy,
            dispatch::{self, Error},
            execution_services::{access_error, project},
            polling_subscription,
            rpc_call::Call,
            stream_access::principal,
        },
    },
};
use std::sync::Arc;
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}

pub fn handle<A: Authenticate + Send + Sync + 'static>(
    runtime: &Arc<Runtime<A>>,
    request: Request,
    now: &crate::timestamp::Timestamp,
) -> Outgoing {
    let call = match Call::parse(&request) {
        Ok(call) => call,
        Err(response) => return response.into(),
    };
    if call.method != "SubscribeToTask" {
        return runtime.respond(request, now);
    }
    let result = (|| {
        let Value::Object(params) = &call.params else {
            return Err(Error::InvalidParams);
        };
        if params
            .keys()
            .any(|k| !matches!(k.as_str(), "id" | "tenant"))
        {
            return Err(Error::InvalidParams);
        }
        let input = GetTaskRequest::from_value(&call.params).map_err(|_| Error::InvalidParams)?;
        let user = runtime
            .authentication
            .authenticate(&request)
            .and_then(|i| i.verify())
            .map_err(access_error)?;
        let bound = principal(&user, &runtime.roles).map_err(access_error)?;
        let request = Arc::new(request);
        let read_runtime = runtime.clone();
        let read_request = request.clone();
        let read_bound = bound.clone();
        let read_id = input.id.clone();
        let read_tenant = input.tenant.clone();
        let check_runtime = runtime.clone();
        let check_id = input.id.clone();
        polling_subscription::open(
            &input.id,
            call.id.clone(),
            move || {
                load(
                    &read_runtime,
                    &read_request,
                    &read_bound,
                    &read_id,
                    read_tenant.as_deref(),
                )
            },
            move || {
                load(
                    &check_runtime,
                    &request,
                    &bound,
                    &check_id,
                    input.tenant.as_deref(),
                )
                .is_ok()
            },
        )
    })();
    match result {
        Ok(stream) => Outgoing::Events(stream),
        Err(error) => {
            let (status, code, message) = error.details();
            dispatch::failure(call.id, status, code, message).into()
        }
    }
}
fn load<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    bound: &Object,
    id: &str,
    tenant: Option<&str>,
) -> Result<Task, Error> {
    let user = runtime
        .authentication
        .authenticate(request)
        .and_then(|i| i.verify())
        .map_err(access_error)?;
    if &principal(&user, &runtime.roles).map_err(access_error)? != bound {
        return Err(Error::Unauthorized);
    }
    let Some(Value::String(owner)) = user.get("tenant_id") else {
        return Err(Error::Forbidden);
    };
    let database = Database::from_config(&runtime.database).map_err(|_| Error::Unavailable)?;
    let store = Store::new(database, owner, |_: &crate::execution::AgentTask| {
        Ok::<(), ()>(())
    })
    .map_err(|_| Error::Unavailable)?;
    let identity = Verified(user);
    let access = RequestPolicy::new(&identity, &store, &runtime.opa, &runtime.roles);
    access.authorize("SubscribeToTask", tenant)?;
    access.check("tasks:read", id).map_err(access_error)?;
    let task = store
        .get(id)
        .map_err(|_| Error::Unavailable)?
        .ok_or(Error::NotFound)?;
    project(&task)
}
