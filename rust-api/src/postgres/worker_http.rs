//! Tenant-scoped worker discovery for the dashboard.
use super::{Transaction, usage::Config};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
    workers::ConnectedRegistry,
};
use std::collections::BTreeSet;

const CONNECTED: &str = "/v1/worker/connected";

pub struct Services<'a> {
    pub database: &'a Config,
    pub opa: &'a Opa,
    pub roles: &'a RoleConfig,
    pub workers: &'a ConnectedRegistry,
}
/// None means unrelated or malformed; Some(None) is the collection route.
pub fn route(path: &str) -> Option<Option<String>> {
    if matches!(
        path,
        "/v1/agent/workers" | "/v1/monitor/workers" | CONNECTED
    ) {
        return Some(None);
    }
    let raw = path.strip_prefix("/v1/agent/workers/")?;
    crate::conversations::worker_sync_http::segment(raw).map(Some)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Option<Response> {
    let worker_id = route(request.path())?;
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => {
            return Some(failure(
                match error {
                    AccessError::Unauthenticated => 401,
                    AccessError::Forbidden => 403,
                    AccessError::Unavailable => 503,
                },
                "identity_unavailable",
            ));
        }
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return Some(failure(403, "tenant_required"));
    };
    if tenant.is_empty() {
        return Some(failure(403, "tenant_required"));
    }
    let input = match build_input(
        &user,
        "workers:read",
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("type".into(), Value::String("worker".into())),
            (
                "id".into(),
                worker_id.clone().map(Value::String).unwrap_or(Value::Null),
            ),
        ]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return Some(failure(401, "invalid_identity")),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Some(failure(403, "forbidden")),
        Err(_) => return Some(failure(503, "policy_unavailable")),
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return Some(response);
    }
    if request.path() == CONNECTED {
        if request.target != CONNECTED || !request.body.is_empty() {
            return Some(failure(422, "invalid_connected_workers_request"));
        }
        // Only a live subscription counts. A recent database heartbeat alone
        // cannot receive a task over the worker stream.
        let Ok(snapshot) = services.workers.snapshot(tenant) else {
            return Some(failure(503, "worker_listing_unavailable"));
        };
        let mut workers = Vec::with_capacity(snapshot.len());
        for worker in snapshot {
            let Ok(heartbeat) =
                crate::timestamp::ProtoTimestamp::from_stored(&worker.last_heartbeat)
            else {
                return Some(failure(503, "worker_listing_unavailable"));
            };
            workers.push(Value::Object(Object::from([
                ("worker_id".into(), Value::String(worker.registration.id)),
                (
                    "agent_name".into(),
                    Value::String(worker.registration.agent_name),
                ),
                (
                    "last_heartbeat".into(),
                    Value::String(heartbeat.as_str().into()),
                ),
            ])));
        }
        return Some(no_store(Response::json(
            200,
            &Value::Object(Object::from([("workers".into(), Value::Array(workers))])),
        )));
    }
    let filter = if worker_id.is_some() {
        // Direct lookup must also find stale/offline workers. Collection filters
        // cannot change the identity of the requested worker.
        Filter {
            online: false,
            hours: 0,
            search: String::new(),
        }
    } else {
        match Filter::parse(&request.target) {
            Ok(filter) => filter,
            Err(()) => return Some(failure(422, "invalid_worker_filter")),
        }
    };
    let result = (|| {
        let connected: BTreeSet<_> = services
            .workers
            .snapshot(tenant)
            .map_err(|_| ())?
            .into_iter()
            .map(|w| w.registration.id)
            .collect();
        let config = services.database;
        let mut connection = config.connect().map_err(|_| ())?;
        // Apply visibility before transferring catalogs: stale rows can contain
        // arbitrarily large historical model registrations.
        let connected_json = json::encode(&Value::Array(
            connected.iter().cloned().map(Value::String).collect(),
        ));
        let utc_now = crate::timestamp::ProtoTimestamp::from_stored(now).map_err(|_| ())?;
        let result = connection
            .query(
                include_str!("../../sql/list_visible_workers.sql"),
                &[
                    Some(tenant),
                    worker_id.as_deref(),
                    Some(utc_now.as_str()),
                    Some(&connected_json),
                    Some(if filter.online { "true" } else { "false" }),
                    Some(&filter.hours.to_string()),
                ],
            )
            .map_err(|_| ())?;
        if result.transaction != Transaction::Idle
            || result.columns.len() != 1
            || !result.command.starts_with("SELECT ")
            || result.rows.len() > 4096
        {
            return Err(());
        }
        let mut rows = Vec::new();
        for row in result.rows {
            let [Some(raw)] = row.as_slice() else {
                return Err(());
            };
            let Value::Object(mut row) = json::parse(raw).map_err(|_| ())? else {
                return Err(());
            };
            let Some(Value::String(id)) = row.get("worker_id") else {
                return Err(());
            };
            let is_connected = connected.contains(id);
            let Some(Value::Array(models)) = row.get("models") else {
                return Err(());
            };
            if !filter.search.is_empty()
                && !models.iter().any(|model| {
                    let text = match model {
                        Value::String(text) => text.clone(),
                        _ => json::encode(model),
                    };
                    text.to_lowercase().contains(&filter.search)
                })
            {
                continue;
            }
            let runtime = classify(&row, is_connected);
            row.insert("is_connected".into(), Value::Bool(is_connected));
            row.insert("worker_runtime".into(), Value::String(runtime.into()));
            row.insert(
                "worker_runtime_label".into(),
                Value::String(
                    if runtime == "rust" {
                        "Rust Worker"
                    } else {
                        "Legacy Python Worker (deprecated)"
                    }
                    .into(),
                ),
            );
            rows.push(Value::Object(row));
        }
        Ok(rows)
    })();
    Some(match result {
        Ok(mut rows) if worker_id.is_some() => match rows.len() {
            0 => failure(404, "worker_not_found"),
            1 => no_store(Response::json(200, &rows.remove(0))),
            _ => failure(503, "worker_listing_unavailable"),
        },
        Ok(rows) => no_store(Response::json(200, &Value::Array(rows))),
        Err(()) => failure(503, "worker_listing_unavailable"),
    })
}
struct Filter {
    online: bool,
    hours: u32,
    search: String,
}
impl Filter {
    fn parse(target: &str) -> Result<Self, ()> {
        let mut filter = Self {
            online: false,
            hours: 24,
            search: String::new(),
        };
        let mut seen = BTreeSet::new();
        for pair in target
            .split_once('?')
            .map_or("", |(_, q)| q)
            .split('&')
            .filter(|p| !p.is_empty())
        {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let decode = crate::conversations::session_listing_http::decode;
            let key = decode(key).ok_or(())?;
            if !matches!(
                key.as_str(),
                "online_only" | "exclude_offline_hours" | "search"
            ) {
                continue;
            }
            if !seen.insert(key.clone()) {
                return Err(());
            }
            let value = decode(value).ok_or(())?;
            match key.as_str() {
                "online_only" => {
                    filter.online = match value.to_ascii_lowercase().as_str() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return Err(()),
                    }
                }
                "exclude_offline_hours" => filter.hours = value.parse().map_err(|_| ())?,
                "search" => filter.search = value.to_lowercase(),
                _ => unreachable!(),
            }
        }
        Ok(filter)
    }
}
fn classify(row: &Object, connected: bool) -> &'static str {
    if connected {
        return "rust";
    }
    let hints: Vec<_> = ["worker_id", "name", "capabilities"]
        .iter()
        .filter_map(|key| row.get(*key))
        .map(|v| json::encode(v).to_lowercase())
        .collect();
    let contains = |markers: &[&str]| {
        hints
            .iter()
            .any(|hint| markers.iter().any(|m| hint.contains(m)))
    };
    if contains(&["python", "agent", "hosted-worker", "hosted_worker"])
        && !contains(&["rust", "codetether-agent", "a2a-rs", "worker-rs"])
    {
        "python"
    } else {
        "rust"
    }
}
fn failure(status: u16, detail: &str) -> Response {
    no_store(Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    ))
}
fn no_store(mut response: Response) -> Response {
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn monitor_alias_uses_the_same_collection_route() {
        assert_eq!(route("/v1/monitor/workers"), route("/v1/agent/workers"));
        assert_eq!(route("/v1/monitor/workers"), Some(None));
        assert_eq!(route("/v1/monitor/workers/other"), None);
        assert_eq!(
            route("/v1/agent/workers/worker-one"),
            Some(Some("worker-one".into()))
        );
    }
}
