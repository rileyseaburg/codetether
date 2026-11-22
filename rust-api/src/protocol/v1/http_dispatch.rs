//! Unified unary/subscription HTTP adapter. Runtime wiring supplies an opener
//! backed by committed task storage and a live resource access checker.
use super::{
    dispatch::{self, Error, Services},
    fields, identifier, optional_string,
    rpc_call::Call,
};
use crate::{
    http::{Outgoing, Request, events::EventStream},
    json::Value,
};
pub fn handle(
    request: &Request,
    services: &mut impl Services,
    mut open_subscription: impl FnMut(&str, Value) -> Result<EventStream, Error>,
) -> Outgoing {
    let call = match Call::parse(request) {
        Ok(call) => call,
        Err(response) => return response.into(),
    };
    if call.method != "SubscribeToTask" {
        return dispatch::handle_call(request, services, call).into();
    }
    let result = (|| {
        let row = fields(&call.params, "subscribe", &["id", "tenant"], &[])
            .map_err(|_| Error::InvalidParams)?;
        let id = identifier(&row, "id").map_err(|_| Error::InvalidParams)?;
        let tenant = optional_string(&row, "tenant").map_err(|_| Error::InvalidParams)?;
        services.authorize(request, "SubscribeToTask", tenant.as_deref())?;
        open_subscription(&id, call.id.clone())
    })();
    match result {
        Ok(stream) => Outgoing::Events(stream),
        Err(error) => {
            let (status, code, message) = error.details();
            dispatch::failure(call.id, status, code, message).into()
        }
    }
}
