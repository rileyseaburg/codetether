//! Current discovery metadata. Parsing a card does not authenticate its issuer,
//! verify signatures, authorize requests, or establish endpoint reachability.
mod schema;
use super::{ModelError, WireModel};
use crate::json::{Object, Value};
#[derive(Clone, Debug, PartialEq)]
pub struct AgentCard {
    wire: Object,
}
impl AgentCard {
    pub fn name(&self) -> &str {
        let Value::String(name) = &self.wire["name"] else {
            unreachable!()
        };
        name
    }
    pub fn fields(&self) -> &Object {
        &self.wire
    }
}
impl WireModel for AgentCard {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let wire = schema::normalize(value, "card")?;
        Ok(Self { wire })
    }
    fn to_value(&self) -> Value {
        Value::Object(self.wire.clone())
    }
}
