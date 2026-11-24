//! Select a durable run, then recheck its identity and routing under claim locks.
use super::{
    Transaction,
    execution_claim::{self, Error, command, one, rows, text},
    execution_rest::{failure, no_store},
    usage::Config,
};
use crate::{
    conversations::worker_sync::{self, IdentityVerifier, WorkerIdentity},
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub fn recognizes(path: &str) -> bool {
    matches!(
        path,
        "/v1/worker/tasks/claim-extended" | "/v1/worker/tasks/claim/extended"
    )
}
#[derive(Default)]
struct Options {
    worker: Option<String>,
    agent: Option<String>,
    caps: Option<Vec<String>>,
    models: Vec<String>,
}
fn name(value: &Value) -> Result<String, Error> {
    match value {
        Value::String(s)
            if !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control) =>
        {
            Ok(s.clone())
        }
        _ => Err(Error::Invalid),
    }
}
fn names(value: &Value) -> Result<Vec<String>, Error> {
    let Value::Array(a) = value else {
        return Err(Error::Invalid);
    };
    if a.len() > 128 {
        return Err(Error::Invalid);
    }
    a.iter().map(name).collect()
}
fn assertion(slot: &mut Option<String>, value: String) -> Result<(), Error> {
    if slot.as_ref().is_some_and(|v| v != &value) {
        return Err(Error::Forbidden);
    }
    *slot = Some(value);
    Ok(())
}
fn parse(request: &Request) -> Result<Options, Error> {
    if request.body.len() > 65536 {
        return Err(Error::Invalid);
    }
    let mut result = Options::default();
    if !request.body.is_empty() {
        let types: Vec<_> = request.header_values("content-type").collect();
        if types.len() != 1
            || !std::str::from_utf8(types[0]).is_ok_and(|v| {
                v.split(';')
                    .next()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
            })
        {
            return Err(Error::Invalid);
        }
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        for (key, value) in body.iter() {
            if ![
                "worker_id",
                "agent_name",
                "capabilities",
                "models_supported",
            ]
            .contains(&key.as_str())
            {
                return Err(Error::Invalid);
            }
            if *value == Value::Null {
                continue;
            }
            match key.as_str() {
                "worker_id" => result.worker = Some(name(value)?),
                "agent_name" => result.agent = Some(name(value)?),
                "capabilities" => result.caps = Some(names(value)?),
                "models_supported" => result.models = names(value)?,
                _ => unreachable!(),
            }
        }
    }
    if let Some((_, query)) = request.target.split_once('?') {
        let (key, value) = query.split_once('=').ok_or(Error::Invalid)?;
        if key != "worker_id" || value.contains('&') {
            return Err(Error::Invalid);
        }
        let value =
            crate::conversations::session_listing_http::decode(value).ok_or(Error::Invalid)?;
        assertion(&mut result.worker, name(&Value::String(value))?)?;
    }
    for (header, slot) in [
        ("x-worker-id", &mut result.worker),
        ("x-agent-name", &mut result.agent),
    ] {
        let values: Vec<_> = request.header_values(header).collect();
        if values.len() > 1 {
            return Err(Error::Invalid);
        }
        if let Some(raw) = values.first() {
            let value = std::str::from_utf8(raw).map_err(|_| Error::Invalid)?;
            assertion(slot, name(&Value::String(value.into()))?)?;
        }
    }
    Ok(result)
}
fn next(
    config: &Config,
    worker: &WorkerIdentity,
    options: &Options,
    now: &Timestamp,
) -> Result<Option<Object>, Error> {
    if worker.id.is_empty() || worker.tenant.is_empty() {
        return Err(Error::Forbidden);
    }
    if options.worker.as_ref().is_some_and(|v| v != &worker.id) {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let registered=one(&mut c,"SELECT to_jsonb(w) FROM workers w WHERE worker_id=$1 AND tenant_id=$2 AND status='active' FOR SHARE",&[Some(&worker.id),Some(&worker.tenant)])?.ok_or(Error::Forbidden)?;
    if options
        .agent
        .as_deref()
        .is_some_and(|a| Some(a) != text(&registered, "name").ok().flatten())
    {
        return Err(Error::Forbidden);
    }
    let actual = crate::workers::normalize_capabilities(
        registered.get("capabilities").unwrap_or(&Value::Null),
    );
    let caps = options.caps.as_ref().unwrap_or(&actual);
    if caps.iter().any(|v| !actual.contains(v)) {
        return Err(Error::Forbidden);
    }
    if actual.iter().any(|v| v == "knative") && !actual.iter().any(|v| v == "persistent") {
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(None);
    }
    let offered = caps.clone();
    let caps = json::encode(&Value::Array(
        caps.iter().cloned().map(Value::String).collect(),
    ));
    let models = json::encode(&Value::Array(
        options.models.iter().cloned().map(Value::String).collect(),
    ));
    let candidates = rows(
        &mut c,
        include_str!("../../sql/extended_claim_candidates.sql"),
        &[
            Some(&worker.id),
            Some(&worker.tenant),
            Some(&now.isoformat()),
            Some(&caps),
            Some(&models),
            Some(crate::queue_order::parameter()),
        ],
    )?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    let full = candidates.len() == 128;
    for candidate in candidates {
        let task = text(&candidate, "task_id")?.ok_or(Error::Unavailable)?;
        let selection = execution_claim::Selection {
            run: text(&candidate, "run_id")?.ok_or(Error::Unavailable)?,
            model: text(&candidate, "model_ref")?,
            capabilities: Some(&offered),
        };
        match execution_claim::claim_selected(config, worker, task, now, &selection) {
            Ok(receipt) => return Ok(Some(receipt)),
            Err(Error::Conflict | Error::Forbidden) => continue,
            Err(e) => return Err(e),
        }
    }
    if full {
        Err(Error::Unavailable)
    } else {
        Ok(None)
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    now: &Timestamp,
) -> Response {
    let worker = match identity.verify_worker() {
        Ok(v) => v,
        Err(worker_sync::Error::Unauthenticated) => return failure(401, "unauthenticated"),
        Err(worker_sync::Error::Forbidden) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "identity_unavailable"),
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let result = parse(request).and_then(|options| next(config, &worker, &options, now));
    match result {
        Ok(value) => {
            let found = value.is_some();
            let mut receipt = value.unwrap_or_else(|| {
                Object::from([
                    ("run_id".into(), Value::Null),
                    ("task_id".into(), Value::Null),
                ])
            });
            receipt.insert("success".into(), Value::Bool(found));
            if !found {
                receipt.insert("message".into(), Value::String("No tasks available".into()));
            }
            no_store(Response::json(200, &Value::Object(receipt)))
        }
        Err(Error::Invalid) => failure(422, "invalid_extended_claim"),
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::OutcomeUnknown) => failure(503, "claim_outcome_unknown"),
        Err(_) => failure(503, "extended_claim_unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(body: &str) -> Request {
        Request {
            method: "POST".into(),
            target: "/v1/worker/tasks/claim-extended".into(),
            headers: vec![crate::http::Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            }],
            body: body.as_bytes().to_vec(),
            trailers: vec![],
        }
    }
    #[test]
    fn claims_validate_assertions_and_bound_advertised_models() {
        let valid = request(
            r#"{"worker_id":"worker","capabilities":["build"],"models_supported":["provider:model"]}"#,
        );
        let parsed = parse(&valid).unwrap();
        assert_eq!(parsed.models, vec!["provider:model"]);
        assert_eq!(parsed.worker.as_deref(), Some("worker"));
        for body in [
            r#"{"models_supported":false}"#,
            r#"{"capabilities":[3]}"#,
            r#"{"tenant_id":"foreign"}"#,
            r#"{"worker_id":""}"#,
        ] {
            assert!(parse(&request(body)).is_err(), "{body}");
        }
        let mut contradictory = request(r#"{"worker_id":"worker"}"#);
        contradictory.target.push_str("?worker_id=other");
        assert!(matches!(parse(&contradictory), Err(Error::Forbidden)));
        let mut duplicate = request("{}");
        duplicate.target.push_str("?worker_id=a&worker_id=b");
        assert!(matches!(parse(&duplicate), Err(Error::Invalid)));
        let body = json::encode(&Value::Object(Object::from([(
            "models_supported".into(),
            Value::Array(vec![Value::String("model".into()); 129]),
        )])));
        assert!(parse(&request(&body)).is_err());
    }
}
