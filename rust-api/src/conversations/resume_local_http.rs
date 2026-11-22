//! HTTP adapter for the local-agent resume branch. The caller must select this
//! branch from the authorized workspace registry, never from request fields.
pub use super::resume_request::route;
use super::{
    access::SessionBinding,
    active_session, local_agent,
    message_write::{self, CommitError},
    resume_local::{self, Services},
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    routing::Config,
    timestamp::Timestamp,
};
pub fn handle(
    request: &Request,
    session: &SessionBinding<'_>,
    config: &Config,
    now: &Timestamp,
    services: Services<'_, impl message_write::Database + active_session::Database>,
) -> Response {
    let body = match super::resume_request::validate(request, session) {
        Ok(body) => body,
        Err(rejected) => {
            let mut response = failure(rejected.status, rejected.code, false, false, false, 0);
            if let Some(method) = rejected.allow {
                response.headers.push(("Allow".into(), method.into()));
            }
            return response;
        }
    };
    let resume = body.resume(session);
    match resume_local::run_with_generated_ids(session, resume, config, now, services) {
        Ok(result) => {
            let mut response = Response::json(200, &result.response);
            response
                .headers
                .push(("Cache-Control".into(), "no-store".into()));
            if result.cache_errors > 0 {
                response.headers.push((
                    "X-CodeTether-Cache-Errors".into(),
                    result.cache_errors.to_string(),
                ));
            }
            response
        }
        Err(result) => {
            use resume_local::Error;
            let (status, code, agent_completed, unknown) = match result.error {
                Error::Forbidden | Error::WrongScope => (403, "forbidden", false, false),
                Error::Preparation(_) | Error::Message(_) => (422, "invalid_resume", false, false),
                Error::EntropyUnavailable => (503, "id_generation_unavailable", false, false),
                Error::Persistence(error) => (
                    if error == CommitError::Denied {
                        403
                    } else {
                        503
                    },
                    "prompt_persistence_failed",
                    false,
                    error == CommitError::OutcomeUnknown,
                ),
                Error::Activation(error) => (
                    if error == CommitError::Denied {
                        403
                    } else {
                        503
                    },
                    "session_activation_failed",
                    true,
                    error == CommitError::OutcomeUnknown,
                ),
                Error::Agent(error) => (
                    502,
                    "agent_resume_failed",
                    false,
                    error == local_agent::Error::OutcomeUnknown,
                ),
            };
            failure(
                status,
                code,
                result.prompt_committed,
                agent_completed,
                unknown,
                result.cache_errors,
            )
        }
    }
}
fn failure(
    status: u16,
    code: &str,
    prompt_committed: bool,
    agent_completed: bool,
    unknown: bool,
    cache_errors: usize,
) -> Response {
    let mut response = Response::json(
        status,
        &Value::Object(Object::from([
            ("success".into(), Value::Bool(false)),
            ("error".into(), Value::String(code.into())),
            ("prompt_committed".into(), Value::Bool(prompt_committed)),
            ("agent_completed".into(), Value::Bool(agent_completed)),
            ("outcome_unknown".into(), Value::Bool(unknown)),
            ("cache_errors".into(), Value::from(cache_errors as u64)),
        ])),
    );
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
