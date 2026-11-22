//! HTTP worker registration backed by one native PostgreSQL transaction.
use super::{
    usage::Config,
    worker_registration::{self, Registration},
};
use crate::{
    conversations::worker_sync::{self, IdentityVerifier},
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    now: &Timestamp,
) -> Option<Response> {
    if request.path() != "/v1/agent/workers/register" {
        return None;
    }
    let worker = match identity.verify_worker() {
        Ok(worker) => worker,
        Err(error) => {
            return Some(failure(
                match error {
                    worker_sync::Error::Unauthenticated => 401,
                    worker_sync::Error::Forbidden => 403,
                    _ => 503,
                },
                "worker_identity_unavailable",
            ));
        }
    };
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return Some(response);
    }
    if request.body.len() > 1024 * 1024 {
        return Some(failure(413, "registration_too_large"));
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() > 1
        || types.first().is_some_and(|raw| {
            std::str::from_utf8(raw).map_or(true, |v| {
                !v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
        })
    {
        return Some(failure(415, "unsupported_media_type"));
    }
    let parsed = (|| {
        let Value::Object(mut body) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
        else {
            return Err(());
        };
        let claimed = string(&mut body, "worker_id")?.ok_or(())?;
        let registration = Registration {
            name: string(&mut body, "name")?.ok_or(())?,
            capabilities: strings(&mut body, "capabilities")?,
            hostname: string(&mut body, "hostname")?,
            models: objects(&mut body, "models")?,
            global_workspace_id: string(&mut body, "global_workspace_id")?,
            workspaces: strings(&mut body, "workspaces")?,
            agents: objects(&mut body, "agents")?,
        };
        Ok((claimed, registration))
    })();
    let Ok((claimed, registration)) = parsed else {
        return Some(failure(422, "invalid_registration"));
    };
    if claimed != worker.id {
        return Some(failure(403, "worker_mismatch"));
    }
    Some(
        match worker_registration::register(config, &worker, &registration, now) {
            Ok(worker) => no_store(Response::json(
                200,
                &Value::Object(Object::from([
                    ("success".into(), Value::Bool(true)),
                    ("worker".into(), Value::Object(worker)),
                ])),
            )),
            Err(worker_registration::Error::Invalid) => failure(422, "invalid_registration"),
            Err(worker_registration::Error::Forbidden) => {
                failure(403, "registration_scope_conflict")
            }
            Err(worker_registration::Error::Unavailable) => {
                failure(503, "registration_unavailable")
            }
            Err(worker_registration::Error::OutcomeUnknown) => {
                failure(503, "registration_outcome_unknown")
            }
        },
    )
}
fn string(body: &mut Object, key: &str) -> Result<Option<String>, ()> {
    match body.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        _ => Err(()),
    }
}
fn array(body: &mut Object, key: &str) -> Result<Vec<Value>, ()> {
    match body.remove(key) {
        None => Ok(vec![]),
        Some(Value::Array(value)) => Ok(value),
        _ => Err(()),
    }
}
fn strings(body: &mut Object, key: &str) -> Result<Vec<String>, ()> {
    array(body, key)?
        .into_iter()
        .map(|v| match v {
            Value::String(v) => Ok(v),
            _ => Err(()),
        })
        .collect()
}
fn objects(body: &mut Object, key: &str) -> Result<Vec<Object>, ()> {
    array(body, key)?
        .into_iter()
        .map(|v| match v {
            Value::Object(v) => Ok(v),
            _ => Err(()),
        })
        .collect()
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
