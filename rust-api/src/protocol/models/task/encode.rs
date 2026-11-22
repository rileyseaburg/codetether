use super::super::{WireModel, fields::put};
use super::Task;
use crate::json::{Object, Value};

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}
fn array<T: WireModel>(values: &[T]) -> Value {
    Value::Array(values.iter().map(WireModel::to_value).collect())
}

impl Task {
    /// Full operational record, matching model_dump(mode='json', by_alias=True,
    /// exclude_none=True). Internal fields remain snake_case as in Python.
    pub(super) fn operational_value(&self) -> Value {
        let mut fields = Object::from([
            ("id".into(), text(&self.id)),
            ("status".into(), text(self.status.as_str())),
            ("artifacts".into(), array(&self.artifacts)),
            ("history".into(), array(&self.history)),
            ("metadata".into(), Value::Object(self.metadata.clone())),
            ("created_at".into(), text(&self.created_at.json_string())),
            ("updated_at".into(), text(&self.updated_at.json_string())),
        ]);
        for (key, value) in [
            ("contextId", &self.context_id),
            ("title", &self.title),
            ("description", &self.description),
            ("worker_id", &self.worker_id),
            ("model_ref", &self.model_ref),
            ("subcall_model_ref", &self.subcall_model_ref),
            (
                "resolved_subcall_model_ref",
                &self.resolved_subcall_model_ref,
            ),
            ("resolved_subcall_source", &self.resolved_subcall_source),
            ("resolved_subcall_warning", &self.resolved_subcall_warning),
        ] {
            put(&mut fields, key, value.as_deref().map(text));
        }
        put(
            &mut fields,
            "progress",
            self.progress.map(|progress| progress.to_value()),
        );
        put(&mut fields, "messages", self.messages.as_deref().map(array));
        put(
            &mut fields,
            "claimed_at",
            self.claimed_at
                .as_ref()
                .map(|time| text(&time.json_string())),
        );
        Value::Object(fields)
    }

    /// A2A-only projection, including the existing Task.a2a_dict timestamp form.
    /// Operational worker, model-routing and other internal fields are omitted.
    pub fn a2a_value(&self) -> Value {
        Value::Object(Object::from([
            ("id".into(), text(&self.id)),
            (
                "contextId".into(),
                self.context_id.as_deref().map(text).unwrap_or(Value::Null),
            ),
            (
                "status".into(),
                Value::Object(Object::from([
                    ("state".into(), text(self.status.canonical().as_str())),
                    (
                        "timestamp".into(),
                        text(&format!("{}Z", self.updated_at.isoformat())),
                    ),
                ])),
            ),
            ("artifacts".into(), array(&self.artifacts)),
            ("history".into(), array(&self.history)),
            ("metadata".into(), Value::Object(self.metadata.clone())),
        ]))
    }
}
