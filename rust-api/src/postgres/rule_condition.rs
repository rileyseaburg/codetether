//! Small declarative rule predicates. No expression evaluation or code execution.
use crate::json::{Object, Value};

pub(super) fn event(config: &Object, kind: &str, data: &Value) -> Result<bool, ()> {
    if config.get("event_type") != Some(&Value::String(kind.into())) {
        return Ok(false);
    }
    let filter = match config.get("filter") {
        None | Some(Value::Null) => return Ok(true),
        Some(Value::Object(filter)) => filter,
        _ => return Err(()),
    };
    if filter.is_empty() {
        return Ok(true);
    }
    let Value::Object(data) = data else {
        return Ok(false);
    };
    Ok(filter.iter().all(|(key, expected)| {
        let actual = data.get(key).unwrap_or(&Value::Null);
        match expected {
            Value::Array(options) => options.contains(actual),
            _ => actual == expected,
        }
    }))
}
pub(super) fn health(
    config: &Object,
    status: &str,
    result: &Value,
    consecutive: i64,
) -> Result<bool, ()> {
    let count = match config.get("consecutive") {
        None => 1,
        Some(Value::Number(n)) => n.as_str().parse::<i64>().map_err(|_| ())?,
        _ => return Err(()),
    };
    if count < 1 {
        return Err(());
    }
    // Consecutive failures count failed/degraded checks, never healthy checks.
    if count > 1 && consecutive < count {
        return Ok(false);
    }
    let condition = match config.get("condition") {
        None => "",
        Some(Value::String(s)) => s.trim(),
        _ => return Err(()),
    };
    if condition.is_empty() {
        return Ok(status != "healthy");
    }
    let (field, value, equals) = if let Some((f, v)) = condition.split_once("==") {
        (f, v, true)
    } else if let Some((f, v)) = condition.split_once("!=") {
        (f, v, false)
    } else {
        return Err(());
    };
    let field = field.trim();
    let value = value.trim();
    if field.is_empty()
        || field.contains(['=', '!'])
        || value.contains("==")
        || value.contains("!=")
    {
        return Err(());
    }
    let expected = if let Some(quote) = value.chars().next().filter(|c| matches!(c, '\'' | '"')) {
        value
            .strip_prefix(quote)
            .and_then(|s| s.strip_suffix(quote))
            .ok_or(())?
    } else {
        value
    };
    if expected.is_empty() {
        return Err(());
    }
    let actual = if field == "status" {
        Some(status.to_owned())
    } else {
        match result {
            Value::Object(row) => row.get(field).and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.as_str().into()),
                Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
                Value::Null => Some("None".into()),
                _ => None,
            }),
            _ => None,
        }
    };
    // Missing fields do not trigger negative predicates.
    Ok(actual.is_some_and(|a| (a == expected) == equals))
}
