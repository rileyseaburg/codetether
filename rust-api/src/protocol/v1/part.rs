use super::{ModelError, WireModel, error, fields, metadata, optional_string};
use crate::json::{Object, Value};
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Text(String),
    Raw(String),
    Url(String),
    Data(Value),
}
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub content: Content,
    pub metadata: Option<Object>,
    pub filename: Option<String>,
    pub media_type: Option<String>,
}
impl WireModel for Part {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let normalized = fields(
            value,
            "part",
            &[
                "text",
                "raw",
                "url",
                "data",
                "metadata",
                "filename",
                "mediaType",
            ],
            &[("media_type", "mediaType")],
        )?;
        let row = &normalized;
        if row.contains_key("kind") || row.contains_key("file") {
            return Err(error("part", "legacy part requires legacy codec"));
        }
        let present: Vec<_> = ["text", "raw", "url", "data"]
            .into_iter()
            .filter(|key| {
                row.get(*key)
                    .is_some_and(|v| *key == "data" || *v != Value::Null)
            })
            .collect();
        let [field] = present.as_slice() else {
            return Err(error("part", "exactly one content field required"));
        };
        let content = if *field == "data" {
            Content::Data(row["data"].clone())
        } else {
            let value =
                optional_string(row, field)?.ok_or_else(|| error(field, "content required"))?;
            match *field {
                "text" => Content::Text(value),
                "url" => Content::Url(value),
                "raw" if valid_base64(&value) => Content::Raw(value),
                _ => return Err(error("raw", "invalid base64")),
            }
        };
        Ok(Self {
            content,
            metadata: metadata(row)?,
            filename: optional_string(row, "filename")?,
            media_type: optional_string(row, "mediaType")?,
        })
    }
    fn to_value(&self) -> Value {
        let (key, value) = match &self.content {
            Content::Text(v) => ("text", Value::String(v.clone())),
            Content::Raw(v) => ("raw", Value::String(canonical_base64(v))),
            Content::Url(v) => ("url", Value::String(v.clone())),
            Content::Data(v) => ("data", v.clone()),
        };
        let mut row = Object::from([(key.into(), value)]);
        for (key, value) in [
            ("filename", &self.filename),
            ("mediaType", &self.media_type),
        ] {
            if let Some(value) = value {
                row.insert(key.into(), Value::String(value.clone()));
            }
        }
        if let Some(value) = &self.metadata {
            row.insert("metadata".into(), Value::Object(value.clone()));
        }
        Value::Object(row)
    }
}
// ProtoJSON accepts standard and URL-safe base64, padded or unpadded.
fn valid_base64(value: &str) -> bool {
    let body = value.trim_end_matches('=');
    let padding = value.len() - body.len();
    body.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"+/-_".contains(&b))
        && body.len() % 4 != 1
        && (padding == 0
            || (padding <= 2
                && value.len().is_multiple_of(4)
                && padding == (4 - body.len() % 4) % 4))
}
fn canonical_base64(value: &str) -> String {
    let mut value = value.replace('-', "+").replace('_', "/");
    while !value.len().is_multiple_of(4) {
        value.push('=');
    }
    value
}
