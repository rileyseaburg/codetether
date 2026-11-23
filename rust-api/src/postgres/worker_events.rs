//! Worker event subscription using verified identity and durable registration.
use super::{
    Transaction,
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
    let mut connection = config.connect().map_err(|_| ())?;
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
    if !request.body.is_empty() {
        return failure(422, "unexpected_stream_parameters");
    }
    let claims = match assertions(request) {
        Ok(value) => value,
        Err(status) => return failure(status, "invalid_stream_identity_assertion"),
    };
    if claims.0.as_ref().is_some_and(|id| id != &worker.id) {
        return failure(403, "worker_mismatch");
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
    if claims.1.as_ref().is_some_and(|name| name != &expected_name) {
        return failure(403, "agent_name_mismatch");
    }
    let expected_capabilities = registered.capabilities.clone();
    let (_, stream) = match registry.connect(registered, now, cursor) {
        Ok(value) => value,
        Err(_) => return failure(503, "subscription_unavailable"),
    };
    let stream = match stream.with_deadline(expires_at) {
        Ok(stream) => stream,
        Err(_) => return failure(401, "worker_credential_expired"),
    };
    let stream = if super::worker_discovery::enabled(&expected_capabilities) {
        let discovery = std::sync::Mutex::new(super::worker_discovery::Discovery::new());
        let config = config.clone();
        let worker = WorkerIdentity {
            id: worker.id.clone(),
            tenant: worker.tenant.clone(),
        };
        stream.with_source(move || {
            let now = Timestamp::now_naive_utc().map_err(|_| std::io::ErrorKind::Other)?;
            discovery
                .lock()
                .map_err(|_| std::io::ErrorKind::Other)?
                .poll(&config, &worker, &now, std::time::Instant::now())
                .map_err(|_| std::io::ErrorKind::PermissionDenied.into())
        })
    } else {
        stream
    };
    let config = config.clone();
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
// These are consistency assertions, never authentication or ownership grants.
fn assertions(request: &Request) -> Result<(Option<String>, Option<String>), u16> {
    let mut worker = None;
    let mut agent = None;
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        let (key, value) = pair.split_once('=').ok_or(422_u16)?;
        let decode = crate::conversations::session_listing_http::decode;
        let key = decode(key).ok_or(422_u16)?;
        let value = decode(value).ok_or(422_u16)?;
        let slot = match key.as_str() {
            "worker_id" => &mut worker,
            "agent_name" => &mut agent,
            _ => return Err(422),
        };
        if slot.is_some()
            || value.is_empty()
            || value.len() > 512
            || value.chars().any(char::is_control)
        {
            return Err(422);
        }
        *slot = Some(value);
    }
    for (header, slot) in [("x-worker-id", &mut worker), ("x-agent-name", &mut agent)] {
        let mut headers = request.header_values(header);
        if let Some(raw) = headers.next() {
            if headers.next().is_some() {
                return Err(422);
            }
            let value = std::str::from_utf8(raw).map_err(|_| 422_u16)?;
            if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
                return Err(422);
            }
            if slot.as_ref().is_some_and(|claim| claim != value) {
                return Err(403);
            }
            *slot = Some(value.to_owned());
        }
    }
    Ok((worker, agent))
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
            password: None,
            endpoint: crate::postgres::usage::Endpoint::Unix(
                "/nonexistent/stream-auth-test".into(),
            ),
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

#[cfg(test)]
mod assertion_tests {
    use super::*;
    fn request(query: &str, headers: &[(&str, &str)]) -> Request {
        Request {
            method: "GET".into(),
            target: format!("{PATH}{query}"),
            headers: headers
                .iter()
                .map(|(k, v)| crate::http::Header {
                    name: k.to_string(),
                    value: v.as_bytes().to_vec(),
                })
                .collect(),
            trailers: vec![],
            body: vec![],
        }
    }
    #[test]
    fn accepts_client_assertions_without_granting_advertised_workspaces() {
        let r = request(
            "?agent_name=My%20Agent&worker_id=worker-1",
            &[
                ("x-worker-id", "worker-1"),
                ("x-agent-name", "My Agent"),
                ("x-codebases", "foreign-workspace"),
                ("x-workspaces", "/foreign"),
            ],
        );
        assert_eq!(
            assertions(&r),
            Ok((Some("worker-1".into()), Some("My Agent".into())))
        );
        assert_eq!(assertions(&request("", &[])), Ok((None, None)));
    }
    #[test]
    fn rejects_duplicate_malformed_and_conflicting_assertions() {
        for query in [
            "?worker_id=a&worker_id=a",
            "?agent_name=a&agent_name=b",
            "?tenant_id=other",
            "?worker_id=%00",
            "?worker_id=%ff",
            "?agent_name=",
            "?worker_id",
        ] {
            assert_eq!(assertions(&request(query, &[])), Err(422), "{query}");
        }
        assert_eq!(
            assertions(&request("?worker_id=a", &[("x-worker-id", "b")])),
            Err(403)
        );
        assert_eq!(
            assertions(&request("", &[("x-worker-id", "a"), ("x-worker-id", "a")])),
            Err(422)
        );
    }
}
