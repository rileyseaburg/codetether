//! Shared transport and JSON-RPC validation for unary and streaming operations.
use super::{dispatch::failure, version};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
};
pub(crate) struct Call {
    pub id: Value,
    pub method: String,
    pub params: Value,
}
impl Call {
    pub fn parse(request: &Request) -> Result<Self, Response> {
        if request.method != "POST" {
            let mut response = failure(Value::Null, 405, -32600, "POST required");
            response.headers.push(("Allow".into(), "POST".into()));
            return Err(response);
        }
        let types: Vec<_> = request.header_values("content-type").collect();
        if !matches!(types.as_slice(), [value] if std::str::from_utf8(value).ok().is_some_and(|s| s.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")))
        {
            return Err(failure(
                Value::Null,
                415,
                -32600,
                "application/json required",
            ));
        }
        let parsed = std::str::from_utf8(&request.body)
            .ok()
            .and_then(|s| json::parse(s).ok());
        let row = match parsed {
            Some(Value::Object(row)) => row,
            Some(_) => {
                return Err(failure(
                    Value::Null,
                    200,
                    -32600,
                    "Request payload validation error",
                ));
            }
            None => return Err(failure(Value::Null, 200, -32700, "Invalid JSON payload")),
        };
        let id = match row.get("id") {
            Some(id @ (Value::String(_) | Value::Number(_) | Value::Null)) => id.clone(),
            _ => {
                return Err(failure(
                    Value::Null,
                    200,
                    -32600,
                    "Request payload validation error",
                ));
            }
        };
        if row.get("jsonrpc") != Some(&Value::String("2.0".into())) {
            return Err(failure(id, 200, -32600, "Request payload validation error"));
        }
        let Some(Value::String(method)) = row.get("method") else {
            return Err(failure(id, 200, -32600, "Request payload validation error"));
        };
        let headers: Result<Vec<_>, _> = request
            .header_values("a2a-version")
            .map(std::str::from_utf8)
            .collect();
        match headers.ok().map(|values| version::require_current(&values)) {
            Some(Ok(())) => {}
            Some(Err(version::VersionError::Unsupported)) => {
                return Err(failure(id, 200, -32009, "Version not supported"));
            }
            _ => return Err(failure(id, 200, -32600, "Invalid version declaration")),
        }
        Ok(Self {
            id,
            method: method.clone(),
            params: row
                .get("params")
                .cloned()
                .unwrap_or(Value::Object(Object::new())),
        })
    }
}
