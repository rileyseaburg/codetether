//! Pure rule predicates ported from rule_engine.py. These functions neither
//! authorize events nor persist cooldowns, audit runs, or dispatch tasks.
mod equality;
use crate::{
    json::{Object, Value},
    protocol::models::python_text,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidFilter,
}
/// Empty/absent filters match any payload. Lists in a filter mean alternatives.
pub fn matches_filter(filter: Option<&Value>, event: &Value) -> Result<bool, Error> {
    let Some(filter) = filter.filter(|v| equality::truthy(v)) else {
        return Ok(true);
    };
    let Value::Object(event) = event else {
        return Ok(false);
    };
    let Value::Object(filter) = filter else {
        return Err(Error::InvalidFilter);
    };
    for (key, expected) in filter.iter() {
        let actual = event.get(key).unwrap_or(&Value::Null);
        let matches = match expected {
            Value::Array(options) => options.iter().any(|option| equality::equal(actual, option)),
            _ => equality::equal(actual, expected),
        };
        if !matches {
            return Ok(false);
        }
    }
    Ok(true)
}
/// Legacy status/result comparison DSL, including the non-healthy fallback.
/// This intentionally does not evaluate executable expressions.
pub fn threshold_matches(condition: &str, status: &str, result: &Object) -> bool {
    let condition = condition.trim_matches(python_whitespace);
    let (parts, equality) = if let Some(parts) = condition.split_once("==") {
        (parts, true)
    } else if let Some(parts) = condition.split_once("!=") {
        (parts, false)
    } else {
        return status != "healthy";
    };
    let field = parts.0.trim_matches(python_whitespace);
    let expected = parts
        .1
        .trim_matches(python_whitespace)
        .trim_matches(['\'', '"']);
    let actual = if field == "status" {
        status.to_owned()
    } else {
        python_text(result.get(field).unwrap_or(&Value::Null))
    };
    (actual == expected) == equality
}
fn python_whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// Cooldown gate for a database rule snapshot. It is not a reservation: the
/// eventual trigger transaction must check/update the cooldown atomically.
pub fn cooldown_active(
    last_triggered: Option<&crate::timestamp::Timestamp>,
    cooldown_seconds: i64,
    now: &crate::timestamp::Timestamp,
) -> bool {
    cooldown_seconds > 0
        && last_triggered.is_some_and(|last| {
            now.elapsed_utc_micros(last) < i128::from(cooldown_seconds) * 1_000_000
        })
}
