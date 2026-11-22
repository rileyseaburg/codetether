//! Pure transient retry policy. Applying a plan requires an atomic check of
//! durable task ownership, status, and the metadata snapshot used here.
mod patterns;
use crate::{
    compat::parse_integer,
    json::{self, Object, Value},
    protocol::models::python_text,
};
pub const ATTEMPT_KEY: &str = "transient_retry_attempts";
pub const LAST_ERROR_KEY: &str = "transient_retry_last_error";
pub const RESUME_KEY: &str = "resume_session_id";
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidAttempts,
}
pub struct Policy {
    max_attempts: String,
}
pub struct Plan {
    pub metadata: Object,
    pub delay_seconds: u32,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            max_attempts: "3".into(),
        }
    }
}
impl Policy {
    pub fn from_env() -> Self {
        Self::from_setting(
            std::env::var("CODETETHER_TRANSIENT_RETRY_MAX_ATTEMPTS")
                .ok()
                .as_deref(),
        )
    }
    pub fn from_setting(raw: Option<&str>) -> Self {
        match raw.and_then(parse_integer) {
            Some(Value::Number(n)) if !n.as_str().starts_with('-') => Self {
                max_attempts: n.as_str().into(),
            },
            _ => Self::default(),
        }
    }
    pub fn max_attempts(&self) -> Value {
        json::parse(&self.max_attempts).expect("validated integer")
    }
    pub fn plan(
        &self,
        status: &str,
        error: Option<&str>,
        metadata: &Object,
    ) -> Result<Option<Plan>, Error> {
        if status != "failed" || !is_transient_failure(error) {
            return Ok(None);
        }
        let used = count(metadata.get(ATTEMPT_KEY))?;
        if compare(&used, &self.max_attempts) != std::cmp::Ordering::Less {
            return Ok(None);
        }
        let updated = next_metadata(metadata, error)?;
        let attempt = increment(&used);
        let delay = if attempt.len() > 1 {
            600
        } else {
            backoff_seconds(attempt.parse().unwrap_or(6))
        };
        Ok(Some(Plan {
            metadata: updated,
            delay_seconds: delay,
        }))
    }
}
pub fn is_permanent_failure(error: Option<&str>) -> bool {
    let lower = error.unwrap_or("").to_lowercase();
    patterns::PERMANENT.iter().any(|p| lower.contains(p))
}
pub fn is_transient_failure(error: Option<&str>) -> bool {
    let Some(error) = error.filter(|s| !s.is_empty()) else {
        return false;
    };
    if is_permanent_failure(Some(error)) {
        return false;
    }
    let lower = error.to_lowercase();
    patterns::TRANSIENT.iter().any(|p| lower.contains(p))
}
pub fn backoff_seconds(attempt: i64) -> u32 {
    if attempt >= 6 {
        600
    } else {
        30_u32 << (attempt.max(1) - 1)
    }
}
pub fn attempts_used(metadata: &Object) -> Result<Value, Error> {
    Ok(json::parse(&count(metadata.get(ATTEMPT_KEY))?).expect("normalized integer"))
}
pub fn next_metadata(metadata: &Object, error: Option<&str>) -> Result<Object, Error> {
    let mut updated = metadata.clone();
    updated.insert(
        ATTEMPT_KEY.into(),
        json::parse(&increment(&count(metadata.get(ATTEMPT_KEY))?)).expect("integer increment"),
    );
    if let Some(error) = error.filter(|s| !s.is_empty()) {
        updated.insert(LAST_ERROR_KEY.into(), Value::String(summarize(error)));
    }
    if let Some(resume) = resume_target(metadata) {
        updated.insert(RESUME_KEY.into(), Value::String(resume));
    }
    Ok(updated)
}
pub fn resume_target(metadata: &Object) -> Option<String> {
    for key in [RESUME_KEY, "worker_session_id", "session_id"] {
        if let Some(value) = metadata.get(key).filter(|v| truthy(v)) {
            let text = python_text(value);
            let text = text.trim_matches(whitespace);
            if !text.is_empty() && !text.starts_with("task-") {
                return Some(text.into());
            }
        }
    }
    None
}
fn summarize(error: &str) -> String {
    let collapsed = error
        .split(whitespace)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.chars().count() > 300 {
        format!("{}...", collapsed.chars().take(300).collect::<String>())
    } else {
        collapsed
    }
}
fn count(value: Option<&Value>) -> Result<String, Error> {
    let text = match value {
        Some(Value::Bool(v)) => if *v { "1" } else { "0" }.into(),
        Some(Value::String(text)) => match parse_integer(text) {
            Some(Value::Number(n)) => n.as_str().into(),
            _ => "0".into(),
        },
        Some(Value::Number(n)) if !n.as_str().contains(['.', 'e', 'E']) => n.as_str().into(),
        Some(Value::Number(n)) => {
            let f = n
                .as_str()
                .parse::<f64>()
                .map_err(|_| Error::InvalidAttempts)?;
            if !f.is_finite() {
                return Err(Error::InvalidAttempts);
            }
            format!("{:.0}", f.trunc())
        }
        _ => "0".into(),
    };
    Ok(if text.starts_with('-') {
        "0".into()
    } else {
        text
    })
}
fn compare(a: &str, b: &str) -> std::cmp::Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}
fn increment(value: &str) -> String {
    let mut bytes = value.as_bytes().to_vec();
    for digit in bytes.iter_mut().rev() {
        if *digit < b'9' {
            *digit += 1;
            return String::from_utf8(bytes).unwrap();
        }
        *digit = b'0';
    }
    let mut result = String::from("1");
    result.push_str(&String::from_utf8(bytes).unwrap());
    result
}
fn whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
        Value::Number(n) => n.as_str().parse::<f64>().is_ok_and(|v| v != 0.0),
    }
}
