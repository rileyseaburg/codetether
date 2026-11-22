use super::RequestError;
use crate::json::{self, Value};

/// Validated request ID, normalized like the Python request model.
#[derive(Clone, Debug, PartialEq)]
pub struct RequestId(Value);

impl RequestId {
    /// Validate an ID. Python also accepts booleans and integral floats as ints.
    pub fn from_value(value: Value) -> Result<Self, RequestError> {
        let value = match value {
            Value::Null | Value::String(_) => value,
            Value::Bool(boolean) => Value::from(i64::from(boolean)),
            Value::Number(ref number) => {
                let spelling = number.as_str();
                if spelling.contains(['.', 'e', 'E']) {
                    let float = spelling
                        .parse::<f64>()
                        .map_err(|_| RequestError::InvalidRequest)?;
                    if !float.is_finite() || float.fract() != 0.0 {
                        return Err(RequestError::InvalidRequest);
                    }
                    let integer = if float == 0.0 {
                        "0".into()
                    } else {
                        format!("{float:.0}")
                    };
                    json::parse(&integer).map_err(|_| RequestError::InvalidRequest)?
                } else if spelling == "-0" {
                    Value::from(0_i64)
                } else {
                    value
                }
            }
            Value::Array(_) | Value::Object(_) => return Err(RequestError::InvalidRequest),
        };
        Ok(Self(value))
    }

    /// The normalized wire value. Null IDs are omitted by root responses.
    pub fn value(&self) -> &Value {
        &self.0
    }
}

impl Default for RequestId {
    fn default() -> Self {
        Self(Value::Null)
    }
}
