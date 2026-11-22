//! Remote resume HTTP branch; authoritative routing selects this handler.
pub use super::resume_request::route;
use super::{
    access::SessionBinding,
    message_write::{self, CommitError},
    resume_notify::Notifier,
    resume_prompt,
    resume_remote::{self, Error, Services},
    resume_request, resume_task,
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
    services: Services<'_, impl message_write::Database + resume_task::Database>,
    notifier: &Notifier<'_>,
) -> Response {
    let body = match resume_request::validate(request, session) {
        Ok(body) => body,
        Err(rejected) => {
            let mut response = failure(rejected.status, rejected.code, false, None, false, 0);
            if let Some(method) = rejected.allow {
                response.headers.push(("Allow".into(), method.into()));
            }
            return response;
        }
    };
    match resume_remote::run_connected(
        session,
        body.resume(session),
        config,
        now,
        services,
        notifier,
    ) {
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
            if result.publication.is_err() {
                response
                    .headers
                    .push(("X-CodeTether-Notification-Errors".into(), "1".into()));
            }
            response
        }
        Err(result) => failed(result),
    }
}
fn failed(result: resume_remote::Failure) -> Response {
    let (status, code, unknown) = match result.error {
        Error::Forbidden
        | Error::WrongScope
        | Error::TaskPreparation(resume_task::Error::Forbidden | resume_task::Error::WrongScope) => {
            (403, "forbidden", false)
        }
        Error::Preparation(_)
        | Error::TaskPreparation(_)
        | Error::Prompt(resume_prompt::Error::Message(_)) => (422, "invalid_resume", false),
        Error::EntropyUnavailable => (503, "id_generation_unavailable", false),
        Error::Prompt(resume_prompt::Error::Persistence(error)) => (
            if error == CommitError::Denied {
                403
            } else {
                503
            },
            "prompt_persistence_failed",
            error == CommitError::OutcomeUnknown,
        ),
        Error::TaskCommit(error) => (
            if error == CommitError::Denied {
                403
            } else {
                503
            },
            "task_persistence_failed",
            error == CommitError::OutcomeUnknown,
        ),
    };
    failure(
        status,
        code,
        result.prompt_committed,
        result.task_id,
        unknown,
        result.cache_errors,
    )
}
fn failure(
    status: u16,
    code: &str,
    prompt_committed: bool,
    task_id: Option<String>,
    unknown: bool,
    cache_errors: usize,
) -> Response {
    let mut response = Response::json(
        status,
        &Value::Object(Object::from([
            ("success".into(), Value::Bool(false)),
            ("error".into(), Value::String(code.into())),
            ("prompt_committed".into(), Value::Bool(prompt_committed)),
            (
                "task_id".into(),
                task_id.map(Value::String).unwrap_or(Value::Null),
            ),
            ("outcome_unknown".into(), Value::Bool(unknown)),
            ("cache_errors".into(), Value::from(cache_errors as u64)),
        ])),
    );
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uncertain_task_commit_keeps_reconciliation_id_and_prompt_state() {
        let response = failed(resume_remote::Failure {
            error: Error::TaskCommit(CommitError::OutcomeUnknown),
            prompt_committed: true,
            cache_errors: 1,
            task_id: Some("task-1".into()),
        });
        assert_eq!(response.status, 503);
        let body = crate::json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap();
        let Value::Object(body) = body else { panic!() };
        assert_eq!(body["task_id"], Value::String("task-1".into()));
        assert_eq!(body["prompt_committed"], Value::Bool(true));
        assert_eq!(body["outcome_unknown"], Value::Bool(true));
    }
}
