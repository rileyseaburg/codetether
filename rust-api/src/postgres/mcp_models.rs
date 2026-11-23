//! Tenant-scoped model catalog assembled from registered worker advertisements.
use super::{
    Transaction,
    execution_claim::{command, rows, text},
    loop_http::Services,
    queue_runs,
};
use crate::{
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
};
use std::collections::BTreeMap;
pub fn definition() -> Value {
    json::parse(r#"{"name":"list_models","description":"List models advertised by your tenant's registered workers, optionally filtering by provider or model name.","inputSchema":{"type":"object","properties":{"provider":{"type":"string","maxLength":256},"search":{"type":"string","maxLength":256}},"additionalProperties":false}}"#).expect("static schema")
}
fn read(
    args: &Object,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Result<Object, HandlerError> {
    if args
        .keys()
        .any(|k| !matches!(k.as_str(), "provider" | "search"))
    {
        return Err(HandlerError::InvalidParams);
    }
    let filter = |key| match args.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) if s.len() <= 256 && !s.chars().any(char::is_control) => {
            Ok(s.trim().to_lowercase())
        }
        _ => Err(HandlerError::InvalidParams),
    };
    let provider = filter("provider")?;
    let search = filter("search")?;
    let permit = || {
        queue_runs::authorize(identity, &services, "workers:read").map_err(|r| match r.status {
            401 => HandlerError::Unauthorized,
            403 => HandlerError::Forbidden,
            _ => HandlerError::Unavailable,
        })
    };
    let initial = permit()?;
    let found = (|| {
        let mut c = services.database.connect().map_err(|_| ())?;
        command(&mut c, "BEGIN", Transaction::InTransaction).map_err(|_| ())?;
        let found = rows(
            &mut c,
            include_str!("../../sql/mcp_worker_models.sql"),
            &[Some(&initial.0)],
        )
        .map_err(|_| ())?;
        command(&mut c, "ROLLBACK", Transaction::Idle).map_err(|_| ())?;
        Ok::<_, ()>(found)
    })()
    .map_err(|_| HandlerError::Unavailable)?;
    if found.len() > 4096
        || found
            .iter()
            .any(|r| r.get("oversized") == Some(&Value::Bool(true)))
    {
        return Err(HandlerError::Unavailable);
    }
    let body = catalog(&found, &provider, &search)?;
    if permit()? != initial {
        return Err(HandlerError::Forbidden);
    }
    let encoded = json::encode(&Value::Object(body.clone()));
    if encoded.len() > 900000 {
        return Err(HandlerError::Unavailable);
    }
    Ok(body)
}
pub fn invoke(
    args: &Object,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Result<Object, HandlerError> {
    let body = read(args, identity, services)?;
    let encoded = json::encode(&Value::Object(body.clone()));
    Ok(Object::from([
        ("resultType".into(), Value::String("complete".into())),
        ("isError".into(), Value::Bool(false)),
        ("structuredContent".into(), Value::Object(body)),
        (
            "content".into(),
            Value::Array(vec![Value::Object(Object::from([
                ("type".into(), Value::String("text".into())),
                ("text".into(), Value::String(encoded)),
            ]))]),
        ),
    ]))
}
struct Model {
    id: String,
    name: String,
    provider: String,
    workers: Vec<String>,
}
fn catalog(rows: &[Object], provider_filter: &str, search: &str) -> Result<Object, HandlerError> {
    let mut models: BTreeMap<String, Model> = BTreeMap::new();
    for row in rows {
        let worker = text(row, "name")
            .map_err(|_| HandlerError::Unavailable)?
            .or(text(row, "worker_id").map_err(|_| HandlerError::Unavailable)?)
            .ok_or(HandlerError::Unavailable)?;
        let Some(Value::Array(advertised)) = row.get("models") else {
            return Err(HandlerError::Unavailable);
        };
        for model in advertised {
            let (id, name, provider, provider_id) = match model {
                Value::String(s) => (s.as_str(), s.as_str(), "", ""),
                Value::Object(o) => {
                    let field = |k| text(o, k).map_err(|_| HandlerError::Unavailable);
                    let id = field("id")?.unwrap_or("");
                    let provider = field("provider")?.unwrap_or("");
                    (
                        id,
                        field("name")?.unwrap_or(id),
                        provider,
                        field("provider_id")?.unwrap_or(provider),
                    )
                }
                _ => return Err(HandlerError::Unavailable),
            };
            if id.is_empty()
                || (!provider_filter.is_empty()
                    && !provider.to_lowercase().contains(provider_filter)
                    && !provider_id.to_lowercase().contains(provider_filter))
                || (!search.is_empty()
                    && !id.to_lowercase().contains(search)
                    && !name.to_lowercase().contains(search))
            {
                continue;
            }
            let entry = models.entry(id.into()).or_insert_with(|| Model {
                id: id.into(),
                name: name.into(),
                provider: if !provider.is_empty() {
                    provider
                } else if !provider_id.is_empty() {
                    provider_id
                } else {
                    "unknown"
                }
                .into(),
                workers: vec![],
            });
            if !entry.workers.iter().any(|w| w == worker) {
                entry.workers.push(worker.into());
            }
        }
    }
    let mut groups: BTreeMap<String, Vec<Model>> = BTreeMap::new();
    for model in models.into_values() {
        groups
            .entry(model.provider.clone())
            .or_default()
            .push(model);
    }
    let mut flat = Vec::new();
    let mut by_provider = Object::new();
    let providers = groups.keys().cloned().map(Value::String).collect();
    for (provider, mut models) in groups {
        models.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        by_provider.insert(
            provider,
            Value::Array(models.iter().map(|m| Value::String(m.id.clone())).collect()),
        );
        for m in models {
            flat.push(Value::Object(Object::from([
                ("id".into(), Value::String(m.id)),
                ("name".into(), Value::String(m.name)),
                ("provider".into(), Value::String(m.provider)),
                (
                    "workers".into(),
                    Value::Array(m.workers.into_iter().map(Value::String).collect()),
                ),
            ])));
        }
    }
    Ok(Object::from([
        ("total".into(), Value::from(flat.len() as u64)),
        ("models".into(), Value::Array(flat)),
        ("providers".into(), Value::Array(providers)),
        ("by_provider".into(), Value::Object(by_provider)),
    ]))
}

/// REST and MCP use the same tenant-scoped worker advertisements.
pub fn recognizes(path: &str) -> bool {
    matches!(path, "/v1/agent/models" | "/v1/monitor/models")
}
pub fn handle(
    request: &crate::http::Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> crate::http::Response {
    use super::execution_rest::{failure, no_store};
    use crate::http::Response;
    if !recognizes(request.path()) {
        return failure(404, "not_found");
    }
    if request.method != "GET" {
        return failure(405, "method_not_allowed");
    }
    if request.target != request.path() || !request.body.is_empty() {
        return failure(422, "invalid_model_catalog_request");
    }
    match read(&Object::new(), identity, services) {
        Ok(mut body) => {
            // Stable catalog order, without a provider-specific model preference.
            let default = match body.get("models") {
                Some(Value::Array(models)) => match models.first() {
                    Some(Value::Object(model)) => model.get("id").cloned().unwrap_or(Value::Null),
                    _ => Value::Null,
                },
                _ => Value::Null,
            };
            body.insert("default".into(), default);
            no_store(Response::json(200, &Value::Object(body)))
        }
        Err(HandlerError::Unauthorized) => failure(401, "authentication_required"),
        Err(HandlerError::Forbidden) => failure(403, "model_catalog_forbidden"),
        Err(_) => failure(503, "model_catalog_unavailable"),
    }
}
