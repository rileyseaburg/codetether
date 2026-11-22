use super::{ModelError, Part, WireModel, fields::*};
use crate::json::{Object, Value};

/// Output artifact with the same defaults and aliases as the Python model.
#[derive(Clone, Debug, PartialEq)]
pub struct Artifact {
    pub artifact_id: String,
    pub parts: Vec<Part>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub metadata: Object,
    pub extensions: Vec<String>,
}
impl WireModel for Artifact {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let fields = object(value, "artifact")?;
        Ok(Self {
            artifact_id: string(get(fields, "artifact_id", "artifactId"), "artifactId", None)?,
            parts: models(fields.get("parts"), "parts")?,
            name: optional_string(fields.get("name"), "name")?,
            description: optional_string(fields.get("description"), "description")?,
            metadata: match fields.get("metadata") {
                None => Object::new(),
                Some(value) => object(value, "metadata")?.clone(),
            },
            extensions: strings(fields.get("extensions"), "extensions")?,
        })
    }
    fn to_value(&self) -> Value {
        let mut fields = Object::from([
            ("artifactId".into(), Value::String(self.artifact_id.clone())),
            (
                "parts".into(),
                Value::Array(self.parts.iter().map(WireModel::to_value).collect()),
            ),
        ]);
        put(&mut fields, "name", self.name.clone().map(Value::String));
        put(
            &mut fields,
            "description",
            self.description.clone().map(Value::String),
        );
        fields.insert("metadata".into(), Value::Object(self.metadata.clone()));
        fields.insert("extensions".into(), array_strings(&self.extensions));
        Value::Object(fields)
    }
}
