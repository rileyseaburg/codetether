//! Current CodeTether `/api/session` contract, with no legacy fallback.
use super::{Error, LocalAgent, Resumed, component};
use crate::json::{self, Object, Value};
impl LocalAgent {
    pub(super) fn native_details(&self, id: &str, directory: &str) -> Result<Object, Error> {
        let response = self
            .client
            .get_json(&format!("/api/session/{}", component(id)))
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Status(response.status));
        }
        let Value::Object(row) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::InvalidHistory)?)
                .map_err(|_| Error::InvalidHistory)?
        else {
            return Err(Error::InvalidHistory);
        };
        if row.get("id") != Some(&Value::String(id.into())) {
            return Err(Error::InvalidHistory);
        }
        let Some(Value::Object(metadata)) = row.get("metadata") else {
            return Err(Error::InvalidHistory);
        };
        if metadata.get("directory") != Some(&Value::String(directory.into())) {
            return Err(Error::Forbidden);
        }
        let Some(Value::Array(messages)) = row.get("messages") else {
            return Err(Error::InvalidHistory);
        };
        if messages.len() > 4096
            || messages
                .iter()
                .any(|m| super::super::history::check_message(m, id).is_err())
        {
            return Err(Error::InvalidHistory);
        }
        Ok(row)
    }
    pub(super) fn native_sessions(&self, directory: &str) -> Result<Vec<Object>, Error> {
        let response = self
            .client
            .get_json("/api/session?limit=4097&offset=0")
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Status(response.status));
        }
        let Value::Array(rows) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::InvalidHistory)?)
                .map_err(|_| Error::InvalidHistory)?
        else {
            return Err(Error::InvalidHistory);
        };
        if rows.len() > 4096 {
            return Err(Error::InvalidHistory);
        }
        let mut result = vec![];
        for row in rows {
            let Value::Object(row) = row else {
                return Err(Error::InvalidHistory);
            };
            if !matches!(row.get("id"),Some(Value::String(id)) if !id.is_empty()) {
                return Err(Error::InvalidHistory);
            }
            if row.get("directory") == Some(&Value::String(directory.into())) {
                result.push(row);
            }
        }
        Ok(result)
    }
    pub(super) fn native_resume(
        &self,
        id: &str,
        directory: &str,
        payload: Option<&Object>,
    ) -> Result<Resumed, Error> {
        let session = self.native_details(id, directory)?;
        let Some(payload) = payload else {
            return Ok(Resumed::Initialized);
        };
        let Some(Value::String(prompt)) = payload.get("content") else {
            return Err(Error::InvalidHistory);
        };
        if prompt.trim().is_empty() || prompt.len() > 512 * 1024 {
            return Err(Error::InvalidHistory);
        }
        // The current blocking prompt route accepts only `message`. Reject a
        // requested configuration change instead of silently discarding it.
        if payload
            .keys()
            .any(|key| !matches!(key.as_str(), "content" | "agent" | "model"))
        {
            return Err(Error::InvalidHistory);
        }
        if let Some(agent) = payload.get("agent").filter(|v| **v != Value::Null)
            && session.get("agent") != Some(agent)
        {
            return Err(Error::InvalidHistory);
        }
        if let Some(model) = payload.get("model").filter(|v| **v != Value::Null) {
            let Some(Value::Object(metadata)) = session.get("metadata") else {
                return Err(Error::InvalidHistory);
            };
            if metadata.get("model") != Some(model) {
                return Err(Error::InvalidHistory);
            }
        }
        let body = json::encode(&Value::Object(Object::from([(
            "message".into(),
            Value::String(prompt.clone()),
        )])));
        let active = self
            .prompts
            .as_ref()
            .map(|owner| owner.upgrade().ok_or(Error::Unavailable))
            .transpose()?;
        let response = self
            .client
            .post_json(
                &format!("/api/session/{}/prompt", component(id)),
                body.as_bytes(),
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        drop(active);
        if response.status != 200 {
            return Err(Error::Status(response.status));
        }
        let Value::Object(result) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::OutcomeUnknown)?)
                .map_err(|_| Error::OutcomeUnknown)?
        else {
            return Err(Error::OutcomeUnknown);
        };
        if result.get("session_id") != Some(&Value::String(id.into()))
            || !matches!(result.get("text"), Some(Value::String(_)))
            || !matches!(result.get("budget_exhausted"), None | Some(Value::Bool(_)))
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(Resumed::Message(Value::Object(result)))
    }
}
