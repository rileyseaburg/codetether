use super::{ModelError, WireModel};
use crate::json::{Object, Value};

pub(super) fn error(field: &'static str, reason: &'static str) -> ModelError {
    ModelError { field, reason }
}
pub(super) fn object<'a>(value: &'a Value, field: &'static str) -> Result<&'a Object, ModelError> {
    match value {
        Value::Object(value) => Ok(value),
        _ => Err(error(field, "expected object")),
    }
}
pub(super) fn get<'a>(fields: &'a Object, name: &str, alias: &str) -> Option<&'a Value> {
    fields.get(alias).or_else(|| fields.get(name))
}
pub(super) fn string(
    value: Option<&Value>,
    name: &'static str,
    default: Option<&str>,
) -> Result<String, ModelError> {
    match value {
        Some(Value::String(text)) => Ok(text.clone()),
        None => default
            .map(str::to_owned)
            .ok_or_else(|| error(name, "field required")),
        _ => Err(error(name, "expected string")),
    }
}
pub(super) fn optional_string(
    value: Option<&Value>,
    name: &'static str,
) -> Result<Option<String>, ModelError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        _ => string(value, name, None).map(Some),
    }
}
pub(super) fn optional_object(
    value: Option<&Value>,
    name: &'static str,
) -> Result<Option<Object>, ModelError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => object(value, name).cloned().map(Some),
    }
}
pub(super) fn strings(
    value: Option<&Value>,
    name: &'static str,
) -> Result<Vec<String>, ModelError> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| string(Some(value), name, None))
            .collect(),
        _ => Err(error(name, "expected array")),
    }
}
pub(super) fn models<T: WireModel>(
    value: Option<&Value>,
    name: &'static str,
) -> Result<Vec<T>, ModelError> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(values)) => values.iter().map(T::from_value).collect(),
        _ => Err(error(name, "expected array")),
    }
}
pub(super) fn optional_model<T: WireModel>(value: Option<&Value>) -> Result<Option<T>, ModelError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => T::from_value(value).map(Some),
    }
}
pub(super) fn put(fields: &mut Object, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        fields.insert(key.to_owned(), value);
    }
}
pub(super) fn array_strings(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::String).collect())
}
