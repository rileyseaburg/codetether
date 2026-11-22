use super::{ModelError, Part, WireModel, error, fields, metadata, optional_string, strings};
use crate::json::{Object, Value};
#[derive(Clone, Debug, PartialEq)]
pub struct Artifact {
    pub artifact_id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub parts: Vec<Part>,
    pub metadata: Option<Object>,
    pub extensions: Vec<String>,
}
impl WireModel for Artifact {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "artifact",
            &[
                "artifactId",
                "name",
                "description",
                "parts",
                "metadata",
                "extensions",
            ],
            &[("artifact_id", "artifactId")],
        )?;
        let artifact_id = optional_string(&row, "artifactId")?
            .filter(|id| !id.is_empty())
            .ok_or_else(|| error("artifactId", "nonempty identifier required"))?;
        let Some(Value::Array(parts)) = row.get("parts") else {
            return Err(error("parts", "nonempty parts required"));
        };
        if parts.is_empty() {
            return Err(error("parts", "nonempty parts required"));
        }
        Ok(Self {
            artifact_id,
            name: optional_string(&row, "name")?,
            description: optional_string(&row, "description")?,
            parts: parts
                .iter()
                .map(Part::from_value)
                .collect::<Result<_, _>>()?,
            metadata: metadata(&row)?,
            extensions: strings(&row, "extensions")?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([
            ("artifactId".into(), Value::String(self.artifact_id.clone())),
            (
                "parts".into(),
                Value::Array(self.parts.iter().map(WireModel::to_value).collect()),
            ),
        ]);
        for (key, value) in [("name", &self.name), ("description", &self.description)] {
            if let Some(value) = value {
                row.insert(key.into(), Value::String(value.clone()));
            }
        }
        if let Some(value) = &self.metadata {
            row.insert("metadata".into(), Value::Object(value.clone()));
        }
        if !self.extensions.is_empty() {
            row.insert(
                "extensions".into(),
                Value::Array(self.extensions.iter().cloned().map(Value::String).collect()),
            );
        }
        Value::Object(row)
    }
}
