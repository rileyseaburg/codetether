use super::RequestId;
use crate::json::{self, Value};
use std::collections::BTreeMap;

/// Errors contain only a category; raw request data is not included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestError {
    Parse,
    InvalidRequest,
}

/// Validated fields accepted by the existing root Python request model.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: RequestId,
    pub method: String,
    pub params: Option<BTreeMap<String, Value>>,
}

impl Request {
    /// Decode a bounded UTF-8 JSON object and validate the request model.
    pub fn parse(input: &str) -> Result<Self, RequestError> {
        Self::from_value(json::parse(input).map_err(|_| RequestError::Parse)?)
    }

    /// Validate a parsed request. Unknown fields are ignored as in Python.
    pub fn from_value(value: Value) -> Result<Self, RequestError> {
        let Value::Object(mut fields) = value else {
            return Err(RequestError::InvalidRequest);
        };
        if let Some(version) = fields.remove("jsonrpc")
            && version != Value::String("2.0".into())
        {
            return Err(RequestError::InvalidRequest);
        }
        let Some(Value::String(method)) = fields.remove("method") else {
            return Err(RequestError::InvalidRequest);
        };
        let params = match fields.remove("params") {
            None | Some(Value::Null) => None,
            Some(Value::Object(params)) => Some(params),
            _ => return Err(RequestError::InvalidRequest),
        };
        let id = RequestId::from_value(fields.remove("id").unwrap_or(Value::Null))?;
        Ok(Self { id, method, params })
    }

    /// Emit the model's normalized fields, including null request fields.
    pub fn to_value(&self) -> Value {
        Value::Object(BTreeMap::from([
            ("jsonrpc".into(), Value::String("2.0".into())),
            ("id".into(), self.id.value().clone()),
            ("method".into(), Value::String(self.method.clone())),
            (
                "params".into(),
                self.params
                    .clone()
                    .map(Value::Object)
                    .unwrap_or(Value::Null),
            ),
        ]))
    }
}
