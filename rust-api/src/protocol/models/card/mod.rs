//! Agent card schema normalization. Parsing advertised security metadata does
//! not authenticate a card or verify its signatures.
mod schema;
use super::{ModelError, WireModel, fields};
use crate::json::{Object, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct AgentCard {
    stored: Value,
    wire: Value,
}
impl AgentCard {
    /// Legacy model_dump(): snake_case names and optional null fields.
    pub fn stored_value(&self) -> Value {
        self.stored.clone()
    }
    pub fn name(&self) -> &str {
        self.text("name")
    }
    pub fn description(&self) -> &str {
        self.text("description")
    }
    pub fn url(&self) -> &str {
        self.text("url")
    }
    pub fn capabilities(&self) -> Value {
        self.stored_object()["capabilities"].clone()
    }
    fn text(&self, field: &str) -> &str {
        let Value::String(text) = &self.stored_object()[field] else {
            unreachable!()
        };
        text
    }
    fn stored_object(&self) -> &Object {
        let Value::Object(object) = &self.stored else {
            unreachable!()
        };
        object
    }
}
impl WireModel for AgentCard {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        Ok(Self {
            stored: schema::normalize(value, "card", false)?.0,
            wire: schema::normalize(value, "card", true)?.0,
        })
    }
    fn to_value(&self) -> Value {
        self.wire.clone()
    }
}
