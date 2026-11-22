use super::{
    ErrorResponse, ProtocolError,
    value::{object, text, truthy},
};
use crate::json::Value;

impl ProtocolError {
    fn details(&self) -> std::collections::BTreeMap<String, Value> {
        object([
            ("code", self.kind.code().into()),
            ("message", text(&self.message)),
        ])
    }

    /// Format the detailed JSON-RPC envelope, including a null request ID.
    pub fn to_jsonrpc_error(&self, request_id: Value) -> Value {
        let mut details = self.details();
        if let Some(data) = self
            .data
            .as_ref()
            .filter(|data| !matches!(data, Value::Null))
        {
            details.insert("data".into(), data.clone());
        } else if let Some(id) = self.task_id.as_ref().filter(|s| !s.is_empty()) {
            details.insert(
                "data".into(),
                Value::Object(object([("task_id", text(id))])),
            );
        }
        Value::Object(object([
            ("jsonrpc", text("2.0")),
            ("id", request_id),
            ("error", Value::Object(details)),
        ]))
    }

    /// Format REST problem details with an explicit UTC timestamp from the caller.
    ///
    /// Passing time explicitly keeps protocol formatting independent of the clock.
    /// `instance` should be the override URI or request URL selected by the caller.
    pub fn to_problem_details(&self, instance: Option<&str>, timestamp: &str) -> Value {
        let mut problem = object([
            ("type", text(format!("urn:a2a:error:{}", self.kind.name()))),
            ("title", text(self.kind.name().replace("Error", " Error"))),
            ("status", i64::from(self.kind.http_status()).into()),
            ("detail", text(&self.message)),
            ("a2a_code", self.kind.code().into()),
            ("timestamp", text(timestamp)),
        ]);
        if let Some(instance) = instance.filter(|s| !s.is_empty()) {
            problem.insert("instance".into(), text(instance));
        }
        if let Some(id) = self.task_id.as_ref().filter(|s| !s.is_empty()) {
            problem.insert("task_id".into(), text(id));
        }
        if let Some(data) = self.data.as_ref().filter(|value| truthy(value)) {
            problem.insert("additional_data".into(), data.clone());
        }
        Value::Object(problem)
    }

    /// Preserve the existing REST response status, media type and field omission.
    pub fn to_http_response(
        &self,
        problem: bool,
        instance: Option<&str>,
        timestamp: &str,
    ) -> ErrorResponse {
        let (content_type, body) = if problem {
            (
                "application/problem+json",
                self.to_problem_details(instance, timestamp),
            )
        } else {
            let mut details = self.details();
            if let Some(data) = self.data.as_ref().filter(|value| truthy(value)) {
                details.insert("data".into(), data.clone());
            }
            (
                "application/json",
                Value::Object(object([("error", Value::Object(details))])),
            )
        };
        ErrorResponse {
            status: self.kind.http_status(),
            content_type,
            body,
        }
    }
}
