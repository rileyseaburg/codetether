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
    let (worker, expires_at) = match identity.verify_worker_stream() {
        Ok(crate::conversations::worker_sync::StreamIdentity { worker, expires_at })
            if !worker.id.is_empty() && worker.id.len() <= 512 && !worker.tenant.is_empty() =>
        {
            (worker, expires_at)
        }
        Ok(_) | Err(Error::Unauthenticated) => return failure(401, "invalid_worker_identity"),
        Err(Error::Forbidden) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "identity_unavailable"),
    };
    if expires_at <= std::time::SystemTime::now() {
        return failure(401, "worker_credential_expired");
    }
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
    let stream = match stream.with_deadline(expires_at) {
        Ok(stream) => stream,
        Err(_) => return failure(401, "worker_credential_expired"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversations::worker_sync::StreamIdentity;
    struct Identity;
    impl IdentityVerifier for Identity {
        fn verify_worker(&self) -> Result<WorkerIdentity, Error> {
            panic!("request-only verification cannot authorize an unbounded stream")
        }
    }
    struct Expired;
    impl IdentityVerifier for Expired {
        fn verify_worker(&self) -> Result<WorkerIdentity, Error> {
            unreachable!()
        }
        fn verify_worker_stream(&self) -> Result<StreamIdentity, Error> {
            Ok(StreamIdentity {
                worker: WorkerIdentity {
                    id: "worker".into(),
                    tenant: "tenant".into(),
                },
                expires_at: std::time::SystemTime::UNIX_EPOCH,
            })
        }
    }
    #[test]
    fn missing_or_expired_stream_authorization_fails_before_database_access() {
        let request = Request {
            method: "GET".into(),
            target: PATH.into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        };
        let config = Config {
            socket: "/nonexistent/stream-auth-test".into(),
            user: "test".into(),
            database: "test".into(),
            timeout: std::time::Duration::from_millis(1),
        };
        let registry = ConnectedRegistry::new(1, 1).unwrap();
        let now = Timestamp::now_naive_utc().unwrap();
        for response in [
            handle(&request, &Identity, &config, &registry, &now),
            handle(&request, &Expired, &config, &registry, &now),
        ] {
            let Outgoing::Buffered(response) = response else {
                panic!("unauthorized stream")
            };
            assert_eq!(response.status, 401);
        }
        assert!(registry.snapshot("tenant").unwrap().is_empty());
    }
}
