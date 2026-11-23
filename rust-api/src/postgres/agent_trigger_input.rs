//! Public workspace-trigger request normalization and routing.
use super::execution_claim::{Error, text};
use crate::{
    conversations::access::WorkspaceBinding,
    dispatch::Prepared,
    http::Request,
    json::{self, Object, Value},
    routing,
};
pub struct Input {
    canonical: Object,
}
impl Input {
    pub fn parse(request: &Request) -> Result<Self, Error> {
        if request.body.len() > 1024 * 1024 || request.target.contains('?') {
            return Err(Error::Invalid);
        }
        let types: Vec<_> = request.header_values("content-type").collect();
        if types.len() != 1
            || !std::str::from_utf8(types[0]).is_ok_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
            })
        {
            return Err(Error::Invalid);
        }
        let Value::Object(mut v) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        if v.keys().any(|k| {
            !matches!(
                k.as_str(),
                "prompt"
                    | "agent"
                    | "model"
                    | "model_ref"
                    | "files"
                    | "worker_personality"
                    | "notify_email"
                    | "metadata"
            )
        }) {
            return Err(Error::Invalid);
        }
        if !matches!(v.get("prompt"),Some(Value::String(s)) if !s.is_empty()&&s.len()<=512*1024&&!s.contains('\0'))
        {
            return Err(Error::Invalid);
        }
        for (key, value) in [
            ("agent", Value::String("build".into())),
            ("model", Value::Null),
            ("model_ref", Value::Null),
            ("worker_personality", Value::Null),
            ("notify_email", Value::Null),
            ("files", Value::Array(vec![])),
            ("metadata", Value::Object(Object::new())),
        ] {
            if !v.contains_key(key) {
                v.insert(key.into(), value);
            }
        }
        for key in ["agent", "model", "model_ref", "worker_personality"] {
            if key != "agent" && v.get(key) == Some(&Value::Null) {
                continue;
            }
            if !matches!(v.get(key),Some(Value::String(s)) if !s.is_empty()&&s.len()<=256&&!s.chars().any(char::is_control))
            {
                return Err(Error::Invalid);
            }
        }
        let Some(Value::Array(files)) = v.get("files") else {
            return Err(Error::Invalid);
        };
        if files.len()>128||files.iter().any(|v|!matches!(v,Value::String(s) if !s.is_empty()&&s.len()<=4096&&!s.starts_with('/')&&!s.contains('\\')&&!s.chars().any(char::is_control)&&!s.split('/').any(|part|matches!(part,".."|".")))){return Err(Error::Invalid);}
        let Some(Value::Object(metadata)) = v.get("metadata") else {
            return Err(Error::Invalid);
        };
        if json::encode(&Value::Object(metadata.clone())).len() > 128 * 1024 {
            return Err(Error::Invalid);
        }
        for key in [
            "session_id",
            "target_agent_name",
            "agent_name",
            "worker_personality",
            "model",
            "model_ref",
        ] {
            if metadata.contains_key(key)
                && metadata.get(key) != Some(&Value::Null)
                && !matches!(metadata.get(key),Some(Value::String(s)) if !s.is_empty()&&s.len()<=512&&!s.chars().any(char::is_control))
            {
                return Err(Error::Invalid);
            }
        }
        let input = Self { canonical: v };
        if input
            .email()?
            .is_some_and(|email| crate::notifications::email::address(email).is_err())
        {
            return Err(Error::Invalid);
        }
        Ok(input)
    }
    pub fn canonical(&self) -> &Object {
        &self.canonical
    }
    pub fn prompt(&self) -> &str {
        match &self.canonical["prompt"] {
            Value::String(v) => v,
            _ => unreachable!(),
        }
    }
    pub fn email(&self) -> Result<Option<&str>, Error> {
        let email = text(&self.canonical, "notify_email")?;
        if email.is_some() {
            return Ok(email);
        }
        text(self.metadata(), "notify_email")
    }
    pub fn requested_session(&self) -> Result<Option<&str>, Error> {
        text(self.metadata(), "session_id")
    }
    fn metadata(&self) -> &Object {
        match &self.canonical["metadata"] {
            Value::Object(v) => v,
            _ => unreachable!(),
        }
    }
    pub fn prepare(
        &self,
        config: &routing::Config,
        workspace: &WorkspaceBinding,
        user: &str,
        session: &str,
    ) -> Result<Prepared, Error> {
        if !workspace.may_write() || user.is_empty() {
            return Err(Error::Forbidden);
        }
        let mut metadata = self.metadata().clone();
        for key in [
            "codetether_provenance",
            "policy_decision",
            "github_installation_id",
            "github_work_key",
            "forgejo_work_key",
            "workflow_stage",
            "post_clone_task",
            "post_review_task",
            "review_task_id",
            "fix_followup",
            "fix_attempt",
            "knative_service_name",
        ] {
            metadata.remove(key);
        }
        for (key, value) in [
            ("tenant_id", workspace.tenant_id()),
            ("user_id", user),
            ("codebase_id", workspace.id()),
            ("codebase_path", workspace.path()),
            ("session_id", session),
            ("source", "workspace-trigger"),
        ] {
            metadata.insert(key.into(), Value::String(value.into()));
        }
        if let Some(email) = self.email()? {
            metadata.insert("notify_email".into(), Value::String(email.into()));
        } else {
            metadata.remove("notify_email");
        }
        metadata.insert("knative".into(), Value::Bool(true));
        metadata.insert("files".into(), self.canonical["files"].clone());
        let agent = text(&self.canonical, "agent")?.ok_or(Error::Invalid)?;
        let Value::Array(files) = &self.canonical["files"] else {
            unreachable!()
        };
        let (routing, metadata) = config
            .select(routing::Request {
                prompt: self.prompt(),
                agent_type: agent,
                file_count: files.len(),
                metadata: &metadata,
                model: text(&self.canonical, "model")?,
                model_ref: text(&self.canonical, "model_ref")?,
                personality: text(&self.canonical, "worker_personality")?,
                target_agent: None,
            })
            .map_err(|_| Error::Invalid)?;
        let title: String = self.prompt().chars().take(80).collect();
        let title = if self.prompt().chars().count() > 80 {
            format!("{title}...")
        } else {
            title
        };
        Ok(Prepared {
            arguments: Object::from([
                ("codebase_id".into(), Value::String(workspace.id().into())),
                ("title".into(), Value::String(title)),
                ("prompt".into(), Value::String(self.prompt().into())),
                ("agent_type".into(), Value::String(agent.into())),
                ("priority".into(), Value::from(0_i64)),
                ("metadata".into(), Value::Object(metadata)),
            ]),
            routing,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn request(body: &str) -> Request {
        Request {
            method: "POST".into(),
            target: "/v1/agent/workspaces/w1/trigger".into(),
            headers: vec![crate::http::Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            }],
            body: body.as_bytes().to_vec(),
            trailers: vec![],
        }
    }
    #[test]
    fn defaults_and_metadata_remain_in_canonical_intent() {
        let input = Input::parse(&request(
            r#"{"prompt":"Review","metadata":{"source":"forgejo-webhook","session_id":"s1"}}"#,
        ))
        .unwrap();
        assert_eq!(input.canonical()["agent"], Value::String("build".into()));
        assert_eq!(input.requested_session().unwrap(), Some("s1"));
        assert_eq!(
            Input::parse(&request(
                r#"{"prompt":"Review","files":[],"agent":"build","metadata":{}}"#
            ))
            .unwrap()
            .canonical(),
            Input::parse(&request(r#"{"prompt":"Review"}"#))
                .unwrap()
                .canonical()
        );
    }
    #[test]
    fn rejects_malformed_inputs_and_path_escape() {
        for body in [
            r#"{"prompt":""}"#,
            r#"{"prompt":"Review","tenant_id":"forged"}"#,
            r#"{"prompt":"Review","files":["../secret"]}"#,
            r#"{"prompt":"Review","agent":null}"#,
            r#"{"prompt":"Review","metadata":[]}"#,
            r#"{"prompt":"Review","notify_email":"invalid"}"#,
        ] {
            assert!(Input::parse(&request(body)).is_err(), "{body}");
        }
    }
}
