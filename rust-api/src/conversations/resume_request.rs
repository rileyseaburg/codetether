//! Shared request contract for local and remote resume branches.
use super::{Resume, access::SessionBinding, session_details_http};
use crate::{
    http::Request,
    json::{self, Object, Value},
};
pub struct Body {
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

pub struct Rejected {
    pub status: u16,
    pub code: &'static str,
    pub allow: Option<&'static str>,
}
pub fn validate(request: &Request, session: &SessionBinding<'_>) -> Result<Body, Rejected> {
    let reject = |status, code| Rejected {
        status,
        code,
        allow: None,
    };
    let resource = route(request.path()).ok_or_else(|| reject(404, "not_found"))?;
    if resource.workspace != session.workspace().id()
        || resource.session != session.id()
        || !session.may_write()
    {
        return Err(reject(403, "forbidden"));
    }
    if request.method != "POST" {
        return Err(Rejected {
            status: 405,
            code: "method_not_allowed",
            allow: Some("POST"),
        });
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
        return Err(reject(415, "unsupported_media_type"));
    }
    Body::parse(&request.body).map_err(|status| reject(status, "invalid_resume_body"))
}
impl Body {
    pub fn resume<'a>(&'a self, session: &'a SessionBinding<'_>) -> Resume<'a> {
        Resume {
            workspace_id: session.workspace().id(),
            session_id: session.id(),
            prompt: self.prompt.as_deref(),
            agent: &self.agent,
            model: self.model.as_deref(),
            model_ref: self.model_ref.as_deref(),
            worker_personality: self.worker_personality.as_deref(),
        }
    }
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
