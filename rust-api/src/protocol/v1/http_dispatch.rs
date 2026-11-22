//! Unified unary/streaming HTTP adapter. Runtime wiring supplies an opener
//! backed by committed task storage and a live resource access checker.
use super::{
    Role, SendConfiguration, SendMessageRequest, StreamResponse, WireModel,
    dispatch::{self, Error, Sent, Services},
    fields, identifier, optional_string,
    rpc_call::Call,
    subscription::{self, Start},
};
use crate::{
    http::{Outgoing, Request, events::EventStream},
    json::Value,
};
pub fn handle(
    request: &Request,
    services: &mut impl Services,
    mut open_subscription: impl FnMut(&str, Value, Start) -> Result<EventStream, Error>,
) -> Outgoing {
    let call = match Call::parse(request) {
        Ok(call) => call,
        Err(response) => return response.into(),
    };
    if !matches!(
        call.method.as_str(),
        "SubscribeToTask" | "SendStreamingMessage"
    ) {
        return dispatch::handle_call(request, services, call).into();
    }
    let result = (|| {
        if call.method == "SendStreamingMessage" {
            return send_stream(request, &call, services, &mut open_subscription);
        }
        let row = fields(&call.params, "subscribe", &["id", "tenant"], &[])
            .map_err(|_| Error::InvalidParams)?;
        let id = identifier(&row, "id").map_err(|_| Error::InvalidParams)?;
        let tenant = optional_string(&row, "tenant").map_err(|_| Error::InvalidParams)?;
        services.authorize(request, "SubscribeToTask", tenant.as_deref())?;
        open_subscription(&id, call.id.clone(), Start::Subscribe)
    })();
    match result {
        Ok(stream) => Outgoing::Events(stream),
        Err(error) => {
            let (status, code, message) = error.details();
            dispatch::failure(call.id, status, code, message).into()
        }
    }
}

fn send_stream(
    request: &Request,
    call: &Call,
    services: &mut impl Services,
    open: &mut impl FnMut(&str, Value, Start) -> Result<EventStream, Error>,
) -> Result<EventStream, Error> {
    let mut input =
        SendMessageRequest::from_value(&call.params).map_err(|_| Error::InvalidParams)?;
    if input.message.role != Role::User {
        return Err(Error::InvalidParams);
    }
    services.authorize(request, "SendStreamingMessage", input.tenant.as_deref())?;
    // A2A specifies that returnImmediately has no effect on streaming. Ask the
    // shared submission service for the committed task without waiting for its
    // completion; the stream supplies subsequent progress.
    input
        .configuration
        .get_or_insert(SendConfiguration {
            accepted_output_modes: vec![],
            push_notification: None,
            history_length: None,
            return_immediately: true,
        })
        .return_immediately = true;
    match services.send(&input)? {
        Sent::Task(task) => {
            if task.id.is_empty() {
                return Err(Error::InvalidResponse);
            }
            dispatch::validate_context(&input, task.context_id.as_deref(), Some(&task.id))?;
            open(
                &task.id,
                call.id.clone(),
                Start::Submitted {
                    context_id: task.context_id.ok_or(Error::InvalidResponse)?,
                    history_length: input.configuration.as_ref().and_then(|c| c.history_length),
                },
            )
        }
        Sent::Message(message) => {
            if message.role != Role::Agent {
                return Err(Error::InvalidResponse);
            }
            dispatch::validate_context(
                &input,
                message.context_id.as_deref(),
                message.task_id.as_deref(),
            )?;
            let event = subscription::event(&call.id, StreamResponse::Message(message))
                .map_err(|_| Error::InvalidResponse)?
                .close_stream();
            let (_sender, stream) = EventStream::channel(1).map_err(|_| Error::Unavailable)?;
            stream
                .with_prefix(vec![event])
                .map_err(|_| Error::Unavailable)
        }
    }
}
