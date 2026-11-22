//! HTTP adapter for the local-agent resume branch. The caller must select this
//! branch from the authorized workspace registry, never from request fields.
use super::{
    Resume,
    access::SessionBinding,
    active_session, local_agent,
    message_write::{self, CommitError},
    resume_local::{self, Services},
    session_details_http,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    routing::Config,
    timestamp::Timestamp,
};
struct Body {
    prompt: Option<String>,
    agent: String,
    model: Option<String>,
    model_ref: Option<String>,
    worker_personality: Option<String>,
}
impl Body {
    fn parse(bytes: &[u8]) -> Result<Self, u16> {
        if bytes.len() > 1024 * 1024 {
            return Err(413);
        }
        let Value::Object(mut value) =
            json::parse(std::str::from_utf8(bytes).map_err(|_| 422_u16)?).map_err(|_| 422_u16)?
        else {
            return Err(422);
        };
        let agent = match value.remove("agent") {
            None => "build".into(),
            Some(Value::String(s)) => s,
            _ => return Err(422),
        };
        fn optional(value: &mut Object, key: &str) -> Result<Option<String>, u16> {
            match value.remove(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s)),
                _ => Err(422),
            }
        }
        Ok(Self {
            agent,
            prompt: optional(&mut value, "prompt")?,
            model: optional(&mut value, "model")?,
            model_ref: optional(&mut value, "model_ref")?,
            worker_personality: optional(&mut value, "worker_personality")?,
        })
    }
}
pub fn route(path: &str) -> Option<session_details_http::Route> {
    session_details_http::route(path.strip_suffix("/resume")?)
}
pub fn handle(
    request: &Request,
    session: &SessionBinding<'_>,
    config: &Config,
    now: &Timestamp,
    services: Services<'_, impl message_write::Database + active_session::Database>,
) -> Response {
    let simple = |status, code| failure(status, code, false, false, false, 0);
    let Some(resource) = route(request.path()) else {
        return simple(404, "not_found");
    };
    if resource.workspace != session.workspace().id()
        || resource.session != session.id()
        || !session.may_write()
    {
        return simple(403, "forbidden");
    }
    if request.method != "POST" {
        let mut response = simple(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() > 1
        || types.first().is_some_and(|raw| {
            let Ok(text) = std::str::from_utf8(raw) else {
                return true;
            };
            let media = text
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            media != "application/json"
                && !(media.starts_with("application/") && media.ends_with("+json"))
        })
    {
        return simple(415, "unsupported_media_type");
    }
    let body = match Body::parse(&request.body) {
        Ok(body) => body,
        Err(status) => return simple(status, "invalid_resume_body"),
    };
    let resume = Resume {
        workspace_id: &resource.workspace,
        session_id: &resource.session,
        prompt: body.prompt.as_deref(),
        agent: &body.agent,
        model: body.model.as_deref(),
        model_ref: body.model_ref.as_deref(),
        worker_personality: body.worker_personality.as_deref(),
    };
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
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn body_defaults_nullable_fields_and_type_rejection() {
        let body = Body::parse(b"{}").unwrap();
        assert_eq!(body.agent, "build");
        assert!(body.prompt.is_none());
        assert!(Body::parse(br#"{"prompt":null,"model":"p/model","extra":true}"#).is_ok());
        for body in [
            "null",
            "[]",
            "bad",
            r#"{"agent":null}"#,
            r#"{"prompt":1}"#,
            r#"{"worker_personality":[]}"#,
        ] {
            assert!(matches!(Body::parse(body.as_bytes()), Err(422)));
        }
        assert!(matches!(
            Body::parse(&vec![b' '; 1024 * 1024 + 1]),
            Err(413)
        ));
    }
    #[test]
    fn only_exact_resume_routes_match() {
        assert!(route("/v1/agent/workspaces/w/sessions/s/resume").is_some());
        assert!(route("/v1/agent/codebases/w/sessions/s/resume").is_some());
        for path in [
            "/v1/agent/workspaces/w/sessions/s",
            "/v1/agent/workspaces/w/sessions/s/resume/",
            "/v1/agent/workspaces/w/sessions/a%2Fb/resume",
        ] {
            assert!(route(path).is_none());
        }
    }
}
