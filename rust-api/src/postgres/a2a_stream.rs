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
            Task,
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
    if !matches!(
        call.method.as_str(),
        "SubscribeToTask" | "SendStreamingMessage"
    ) {
        return runtime.respond(request, now);
    }
    let result = (|| {
        let user = runtime
            .authentication
            .authenticate(&request)
            .and_then(|i| i.verify())
            .map_err(access_error)?;
        let bound = principal(&user, &runtime.roles).map_err(access_error)?;
        let Some(Value::String(owner)) = user.get("tenant_id") else {
            return Err(Error::Forbidden);
        };
        let database = Database::from_config(&runtime.database).map_err(|_| Error::Unavailable)?;
        let store = Store::new(database, owner, |_: &crate::execution::AgentTask| {
            Ok::<(), ()>(())
        })
        .map_err(|_| Error::Unavailable)?;
        let identity = Verified(user.clone());
        let access = RequestPolicy::new(&identity, &store, &runtime.opa, &runtime.roles);
        let mut authorize =
            |_: &Request, method: &str, tenant: Option<&str>| access.authorize(method, tenant);
        let mut submit = |input: &crate::protocol::v1::SendMessageRequest| {
            let (task, publication_failed) = super::a2a_submit::send(runtime, &user, input, now)?;
            if publication_failed {
                eprintln!("A2A task committed; worker notification failed");
            }
            Ok(dispatch::Sent::Task(task))
        };
        let mut services = crate::protocol::v1::execution_services::ExecutionServices {
            submit: &mut submit,
            repository: &store,
            access: &access,
            now,
            authorize_request: &mut authorize,
        };
        let request = Arc::new(request);
        Ok(crate::protocol::v1::http_dispatch::handle(
            &request,
            &mut services,
            |id, rpc_id, start| {
                let read_runtime = runtime.clone();
                let read_request = request.clone();
                let read_bound = bound.clone();
                let read_id = id.to_owned();
                let check_runtime = runtime.clone();
                let check_request = request.clone();
                let check_bound = bound.clone();
                let check_id = id.to_owned();
                polling_subscription::open_started(
                    id,
                    rpc_id,
                    start,
                    move || load(&read_runtime, &read_request, &read_bound, &read_id, None),
                    move || {
                        load(
                            &check_runtime,
                            &check_request,
                            &check_bound,
                            &check_id,
                            None,
                        )
                        .is_ok()
                    },
                )
            },
        ))
    })();
    match result {
        Ok(response) => response,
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
