use super::{ModelError, WireModel, fields::*, legacy};
use crate::json::{Object, Value};

/// File payload. The current API accepts bytes, URI, both, or neither.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct FileContent {
    pub bytes: Option<String>,
    pub uri: Option<String>,
    pub mime_type: Option<String>,
    pub name: Option<String>,
}
impl WireModel for FileContent {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let fields = object(value, "file")?;
        Ok(Self {
            bytes: optional_string(fields.get("bytes"), "bytes")?,
            uri: optional_string(fields.get("uri"), "uri")?,
            mime_type: optional_string(get(fields, "mime_type", "mimeType"), "mimeType")?,
            name: optional_string(fields.get("name"), "name")?,
        })
    }
    fn to_value(&self) -> Value {
        let mut fields = Object::new();
        for (name, value) in [
            ("bytes", &self.bytes),
            ("uri", &self.uri),
            ("mimeType", &self.mime_type),
            ("name", &self.name),
        ] {
            put(&mut fields, name, value.clone().map(Value::String));
        }
        Value::Object(fields)
    }
}

/// Message content, retaining the Python API's permissive `kind` field.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub kind: String,
    pub text: Option<String>,
    pub file: Option<FileContent>,
    pub data: Option<Value>,
    pub metadata: Option<Object>,
}
impl WireModel for Part {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let fields = legacy::normalize(object(value, "part")?)?;
        optional_string(fields.get("type"), "type")?;
        Ok(Self {
            kind: string(fields.get("kind"), "kind", Some("text"))?,
            text: optional_string(fields.get("text"), "text")?,
            file: optional_model(fields.get("file"))?,
            data: fields
                .get("data")
                .filter(|value| !matches!(value, Value::Null))
                .cloned(),
            metadata: optional_object(fields.get("metadata"), "metadata")?,
        })
    }
    fn to_value(&self) -> Value {
        let mut fields = Object::from([("kind".into(), Value::String(self.kind.clone()))]);
        put(&mut fields, "text", self.text.clone().map(Value::String));
        put(
            &mut fields,
            "file",
            self.file.as_ref().map(WireModel::to_value),
        );
        put(&mut fields, "data", self.data.clone());
        put(
            &mut fields,
            "metadata",
            self.metadata.clone().map(Value::Object),
        );
        Value::Object(fields)
    }
}
