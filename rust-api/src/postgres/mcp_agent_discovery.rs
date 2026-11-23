//! Combine authorized registry agents and worker visibility without global reads.
use super::{conversation_runtime::Runtime, loop_http::Services};
use crate::{
    http::Request,
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
    protocol::v1::{AgentCard, WireModel},
    registry::Registry,
    timestamp::Timestamp,
    workers::ConnectedWorker,
};
use std::collections::BTreeSet;
pub fn definition() -> Value {
    json::parse(r#"{"name":"discover_agents","description":"Discover your tenant's registered agents, connected workers, and recent active worker pools.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}"#).expect("static discovery schema")
}
pub fn invoke<A>(
    args: &Object,
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Result<Object, HandlerError> {
    if !args.is_empty() {
        return Err(HandlerError::InvalidParams);
    }
    let tenant = super::mcp_registry::authorize(
        identity,
        &Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
        },
        "agent:read",
    )?;
    let config = runtime.mcp.as_ref().ok_or(HandlerError::Unavailable)?;
    let registry = Registry::for_tenant(
        config
            .registry
            .as_ref()
            .ok_or(HandlerError::Unavailable)?
            .clone(),
        &tenant,
    )
    .map_err(|_| HandlerError::Unavailable)?;
    let request = Request {
        method: "GET".into(),
        target: "/v1/agent/workers?exclude_offline_hours=0".into(),
        headers: vec![],
        trailers: vec![],
        body: vec![],
    };
    let response = super::worker_http::handle(
        &request,
        identity,
        super::worker_http::Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
            workers: &runtime.workers,
        },
        now,
    )
    .ok_or(HandlerError::Unavailable)?;
    match response.status {
        200 => (),
        401 => return Err(HandlerError::Unauthorized),
        403 => return Err(HandlerError::Forbidden),
        _ => return Err(HandlerError::Unavailable),
    }
    let Value::Array(workers) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| HandlerError::Unavailable)?)
            .map_err(|_| HandlerError::Unavailable)?
    else {
        return Err(HandlerError::Unavailable);
    };
    let agents = registry
        .discover_bounded(config.agent_max_age_seconds, false, now, 4096)
        .map_err(|_| HandlerError::Unavailable)?;
    let connected = runtime
        .workers
        .snapshot(&tenant)
        .map_err(|_| HandlerError::Unavailable)?;
    let result = merge(
        agents,
        connected,
        workers,
        config.agent_max_age_seconds,
        now,
    )?;
    super::mcp_registry::output(false,Object::from([
        ("count".into(),Value::from(result.len() as u64)),("agents".into(),Value::Array(result)),
        ("routing_note".into(),Value::String("Agent roles identify routing targets; worker pools are execution capacity, not direct A2A endpoints. Discovery does not grant authorization or prove endpoint reachability.".into())),
    ]))
}
fn merge(
    agents: Vec<Value>,
    connected: Vec<ConnectedWorker>,
    workers: Vec<Value>,
    age: i64,
    now: &Timestamp,
) -> Result<Vec<Value>, HandlerError> {
    let mut output = vec![];
    let mut pairs = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for agent in agents {
        let Value::Object(mut agent) = agent else {
            return Err(HandlerError::Unavailable);
        };
        let card = AgentCard::from_value(agent.get("card").ok_or(HandlerError::Unavailable)?)
            .map_err(|_| HandlerError::Unavailable)?;
        let mut projected = crate::mcp::agent_card::invoke(&Object::new(), Some(&card))?;
        let Some(Value::Object(mut projected)) = projected.remove("structuredContent") else {
            return Err(HandlerError::Unavailable);
        };
        if let (Some(Value::String(role)), Some(Value::String(id))) =
            (agent.get("role"), agent.get("instance_id"))
        {
            pairs.insert((role.clone(), id.clone()));
        }
        if let Some(Value::String(id)) = agent.get("instance_id") {
            ids.insert(id.clone());
        }
        for key in ["role", "instance_id", "last_seen", "models_supported"] {
            projected.insert(key.into(), agent.remove(key).unwrap_or(Value::Null));
        }
        projected.insert("source".into(), Value::String("agent_registry".into()));
        output.push(Value::Object(projected));
    }
    for worker in connected {
        let registration = worker.registration;
        if !pairs.insert((registration.agent_name.clone(), registration.id.clone())) {
            continue;
        }
        ids.insert(registration.id.clone());
        let capabilities = Object::from([
            ("streaming".into(), Value::Bool(false)),
            ("push_notifications".into(), Value::Bool(false)),
            (
                "worker_capabilities".into(),
                strings(registration.capabilities),
            ),
            ("codebases".into(), strings(registration.codebases)),
            ("is_busy".into(), Value::Bool(worker.busy)),
            (
                "current_task_id".into(),
                worker
                    .current_task
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            ),
        ]);
        output.push(Value::Object(Object::from([
            (
                "name".into(),
                Value::String(format!("{}:{}", registration.agent_name, registration.id)),
            ),
            ("role".into(), Value::String(registration.agent_name)),
            ("instance_id".into(), Value::String(registration.id)),
            (
                "description".into(),
                Value::String("Connected worker".into()),
            ),
            ("url".into(), Value::Null),
            ("capabilities".into(), Value::Object(capabilities)),
            (
                "last_seen".into(),
                Value::String(worker.last_heartbeat.isoformat()),
            ),
            ("source".into(), Value::String("sse_worker_registry".into())),
        ])));
    }
    for worker in workers {
        let Value::Object(mut worker) = worker else {
            return Err(HandlerError::Unavailable);
        };
        if worker.get("status") != Some(&Value::String("active".into()))
            || (age > 0 && !crate::workers::worker_recent(Some(&worker), age, now))
        {
            continue;
        }
        let Some(Value::String(id)) = worker.remove("worker_id") else {
            return Err(HandlerError::Unavailable);
        };
        if !ids.insert(id.clone()) {
            continue;
        }
        let Some(Value::Array(models)) = worker.remove("models") else {
            return Err(HandlerError::Unavailable);
        };
        let capabilities = Object::from([
            ("streaming".into(), Value::Bool(false)),
            ("push_notifications".into(), Value::Bool(false)),
            ("routing_supported".into(), Value::Bool(false)),
            (
                "worker_name".into(),
                worker.remove("name").unwrap_or(Value::Null),
            ),
            (
                "hostname".into(),
                worker.remove("hostname").unwrap_or(Value::Null),
            ),
            ("status".into(), Value::String("active".into())),
            ("models_count".into(), Value::from(models.len() as u64)),
            (
                "models_sample".into(),
                Value::Array(models.into_iter().take(10).collect()),
            ),
            (
                "worker_capabilities".into(),
                worker.remove("capabilities").unwrap_or(Value::Null),
            ),
        ]);
        output.push(Value::Object(Object::from([
            ("name".into(), Value::String(format!("worker:{id}"))),
            ("role".into(), Value::Null),
            ("instance_id".into(), Value::String(id)),
            (
                "description".into(),
                Value::String("Registered worker pool".into()),
            ),
            ("url".into(), Value::Null),
            ("capabilities".into(), Value::Object(capabilities)),
            (
                "last_seen".into(),
                worker.remove("last_seen").unwrap_or(Value::Null),
            ),
            ("source".into(), Value::String("workers_table".into())),
        ])));
    }
    Ok(output)
}
fn strings(values: Vec<String>) -> Value {
    Value::Array(values.into_iter().map(Value::String).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn combines_sources_without_duplicate_instances_or_stale_worker_pools() {
        let now = Timestamp::from_value(&Value::String("2026-01-03T00:00:00".into())).unwrap();
        let connections = crate::workers::ConnectedRegistry::new(8, 8).unwrap();
        let mut streams = vec![];
        for id in ["duplicate", "connected-only"] {
            let (_, stream) = connections
                .connect(
                    crate::workers::Registration {
                        tenant: "t1".into(),
                        id: id.into(),
                        agent_name: "reviewer".into(),
                        codebases: vec!["workspace".into()],
                        capabilities: vec!["persistent".into()],
                    },
                    &now,
                    None,
                )
                .unwrap();
            streams.push(stream);
        }
        let card = crate::protocol::v1::discovery::Discovery::new("https://example.test")
            .unwrap()
            .card()
            .to_value();
        let agents = vec![Value::Object(Object::from([
            ("card".into(), card),
            ("role".into(), Value::String("reviewer".into())),
            ("instance_id".into(), Value::String("duplicate".into())),
        ]))];
        let Value::Array(workers)=json::parse(r#"[
            {"worker_id":"duplicate","status":"active","last_seen":"2026-01-03T00:00:00","models":[]},
            {"worker_id":"pool","status":"active","last_seen":"2026-01-03T00:00:00","models":["0","1","2","3","4","5","6","7","8","9","10"]},
            {"worker_id":"stale","status":"active","last_seen":"2020-01-01T00:00:00","models":[]},
            {"worker_id":"offline","status":"offline","last_seen":"2026-01-03T00:00:00","models":[]}
        ]"#).unwrap() else{panic!()};
        let result = merge(
            agents,
            connections.snapshot("t1").unwrap(),
            workers,
            120,
            &now,
        )
        .unwrap();
        assert_eq!(result.len(), 3);
        let Value::Object(pool) = &result[2] else {
            panic!()
        };
        assert_eq!(pool["instance_id"], Value::String("pool".into()));
        assert_eq!(pool["role"], Value::Null);
        let Value::Object(capabilities) = &pool["capabilities"] else {
            panic!()
        };
        assert_eq!(capabilities["routing_supported"], Value::Bool(false));
        let Value::Array(sample) = &capabilities["models_sample"] else {
            panic!()
        };
        assert_eq!(sample.len(), 10);
        assert_eq!(capabilities["models_count"], Value::from(11_u64));
        assert!(!json::encode(&Value::Array(result)).contains("stale"));
        drop(streams);
    }
}
