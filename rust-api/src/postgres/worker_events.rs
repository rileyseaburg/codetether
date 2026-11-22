//! Worker event subscription using verified identity and durable registration.
use super::{
    Session, Transaction,
    execution_claim::{command, one, text},
    usage::Config,
};
use crate::{
    conversations::worker_sync::{Error, IdentityVerifier, WorkerIdentity},
    http::{Outgoing, Request, Response, events::Event},
    json::{Object, Value},
    timestamp::Timestamp,
    workers::{ConnectedRegistry, Registration},
};

pub const PATH: &str = "/v1/worker/tasks/stream";

fn registration(config: &Config, worker: &WorkerIdentity) -> Result<Option<Registration>, ()> {
    let mut connection = Session::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| ())?;
    command(&mut connection, "BEGIN", Transaction::InTransaction).map_err(|_| ())?;
    let Some(row) = one(&mut connection,
        "SELECT jsonb_build_object('name',name,'capabilities',capabilities) FROM workers WHERE worker_id=$1 AND tenant_id=$2 AND status='active'",
        &[Some(&worker.id), Some(&worker.tenant)]).map_err(|_| ())? else { return Ok(None) };
    let name = text(&row, "name").map_err(|_| ())?.ok_or(())?;
    let capabilities = match row.get("capabilities") {
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| match value {
                Value::String(value) => Ok(value.clone()),
                _ => Err(()),
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(Value::Null) | None => vec![],
        _ => return Err(()),
    };
    Ok(Some(Registration {
        tenant: worker.tenant.clone(),
        id: worker.id.clone(),
        agent_name: name.into(),
        // Advertisements never confer ownership; notification uses the database.
        codebases: vec![],
        capabilities,
    }))
}

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    registry: &ConnectedRegistry,
    now: &Timestamp,
) -> Outgoing {
    let worker = match identity.verify_worker() {
        Ok(worker)
            if !worker.id.is_empty() && worker.id.len() <= 512 && !worker.tenant.is_empty() =>
        {
            worker
        }
        Ok(_) | Err(Error::Unauthenticated) => return failure(401, "invalid_worker_identity"),
        Err(Error::Forbidden) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "identity_unavailable"),
    };
    if request.method != "GET" {
        let mut response = Response::json(405, &Value::Null);
        response.headers.push(("Allow".into(), "GET".into()));
        return response.into();
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "unexpected_stream_parameters");
    }
    // This endpoint is for credential-bearing workers, not browser navigation.
    if request.header_values("origin").next().is_some() {
        return failure(403, "origin_not_allowed");
    }
    let mut cursors = request.header_values("last-event-id");
    let cursor = match cursors.next().map(std::str::from_utf8).transpose() {
        Ok(value)
            if cursors.next().is_none()
                && value.is_none_or(|s| s.len() <= 512 && !s.chars().any(char::is_control)) =>
        {
            value
        }
        _ => return failure(422, "invalid_event_cursor"),
    };
    let registered = match registration(config, &worker) {
        Ok(Some(value)) => value,
        Ok(None) => return failure(403, "worker_not_registered"),
        Err(()) => return failure(503, "registration_unavailable"),
    };
    let expected_name = registered.agent_name.clone();
    let expected_capabilities = registered.capabilities.clone();
    let (_, stream) = match registry.connect(registered, now, cursor) {
        Ok(value) => value,
        Err(_) => return failure(503, "subscription_unavailable"),
    };
    let config = Config {
        socket: config.socket.clone(),
        user: config.user.clone(),
        database: config.database.clone(),
        timeout: config.timeout,
    };
    let connected = match Event::json(
        Some("connected"),
        None,
        &Value::Object(Object::from([(
            "worker_id".into(),
            Value::String(worker.id.clone()),
        )])),
    ) {
        Ok(event) => event,
        Err(_) => return failure(503, "subscription_unavailable"),
    };
    // Revocation/deletion or dependency failure closes delivery. Never keep a
    // database connection or row lock alive for the lifetime of an SSE stream.
    let stream = stream.with_delivery_check(move || {
        registration(&config, &worker).is_ok_and(|r| {
            r.is_some_and(|r| {
                r.agent_name == expected_name && r.capabilities == expected_capabilities
            })
        })
    });
    match stream.prepend_event(connected) {
        Ok(stream) => Outgoing::Events(stream),
        Err(_) => failure(503, "subscription_unavailable"),
    }
}
fn failure(status: u16, detail: &str) -> Outgoing {
    let mut response = Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    );
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response.into()
}
