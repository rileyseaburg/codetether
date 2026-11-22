//! Preparation of cron/rule/manual task submissions. No persistence or worker
//! notification occurs here; callers must authorize the resulting request.
mod decimal;
use crate::{
    json::{self, Object, Value},
    routing::{self, Config, Decision, Request},
};
pub struct Job<'a> {
    pub id: &'a str,
    pub run_id: &'a str,
    pub name: &'a str,
    pub template: &'a Value,
    pub tenant_id: Option<&'a str>,
    pub user_id: Option<&'a str>,
    pub trigger_mode: &'a str,
}
pub struct Prepared {
    /// Arguments to the legacy bridge create_task call; not a committed task.
    pub arguments: Object,
    pub routing: Decision,
}
pub fn prepare(config: &Config, job: Job<'_>) -> Result<Prepared, routing::Error> {
    let empty = Object::new();
    let template = match job.template {
        Value::Object(object) => object,
        _ => &empty,
    };
    let mut metadata = match template.get("metadata") {
        Some(Value::Object(object)) => object.clone(),
        _ => Object::new(),
    };
    let agent_type = text(template.get("agent_type")).unwrap_or("build");
    let default_prompt = format!("Run cronjob \"{}\".", job.name);
    let prompt = text(template.get("prompt"))
        .or_else(|| text(template.get("description")))
        .unwrap_or(&default_prompt);
    let default_title = format!(
        "{}: {}",
        if job.trigger_mode == "manual" {
            "Manual"
        } else {
            "Cronjob"
        },
        job.name
    );
    let title = text(template.get("title")).unwrap_or(&default_title);
    for (key, value) in [
        ("cronjob_id", Some(job.id)),
        ("cronjob_run_id", Some(job.run_id)),
        ("trigger_mode", Some(job.trigger_mode)),
        ("tenant_id", job.tenant_id.filter(|v| !v.is_empty())),
        ("user_id", job.user_id.filter(|v| !v.is_empty())),
    ] {
        if let Some(value) = value
            && !metadata.contains_key(key)
        {
            metadata.insert(key.into(), Value::String(value.into()));
        }
    }
    let fallback = |key| text(template.get(key)).or_else(|| text(metadata.get(key)));
    let (routing, metadata) = config.select(Request {
        prompt,
        agent_type,
        file_count: 0,
        metadata: &metadata,
        model: fallback("model"),
        model_ref: fallback("model_ref"),
        target_agent: None,
        personality: fallback("worker_personality"),
    })?;
    let arguments = Object::from([
        (
            "codebase_id".into(),
            text(template.get("codebase_id"))
                .map(|v| Value::String(v.into()))
                .unwrap_or(Value::Null),
        ),
        ("title".into(), Value::String(title.into())),
        ("prompt".into(), Value::String(prompt.into())),
        ("agent_type".into(), Value::String(agent_type.into())),
        ("priority".into(), priority(template.get("priority"))),
        (
            "model".into(),
            metadata.get("model").cloned().unwrap_or(Value::Null),
        ),
        ("metadata".into(), Value::Object(metadata)),
        (
            "model_ref".into(),
            routing
                .model_ref
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
    ]);
    Ok(Prepared { arguments, routing })
}
fn text(value: Option<&Value>) -> Option<&str> {
    match value {
        Some(Value::String(value)) => {
            let value = value.trim_matches(whitespace);
            (!value.is_empty()).then_some(value)
        }
        _ => None,
    }
}
fn whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}
/// Python _coerce_int preserves integer/bool JSON values, parses decimal
/// strings (Unicode digits and separators), and defaults other values to zero.
fn priority(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Bool(_)) => value.unwrap().clone(),
        Some(Value::Number(n)) if !n.as_str().contains(['.', 'e', 'E']) => value.unwrap().clone(),
        Some(Value::String(text)) => parse_integer(text).unwrap_or_else(|| 0_i64.into()),
        _ => 0_i64.into(),
    }
}
fn parse_integer(text: &str) -> Option<Value> {
    let text = text.trim_matches(whitespace);
    let (negative, text) = if let Some(text) = text.strip_prefix('-') {
        (true, text)
    } else {
        (false, text.strip_prefix('+').unwrap_or(text))
    };
    let mut digits = String::new();
    let mut last_digit = false;
    for ch in text.chars() {
        if ch == '_' {
            if !last_digit {
                return None;
            }
            last_digit = false;
            continue;
        }
        let digit = decimal::ZEROES.iter().find_map(|zero| {
            let value = (ch as u32).wrapping_sub(*zero);
            (value < 10).then_some(value)
        })?;
        digits.push(char::from(b'0' + digit as u8));
        last_digit = true;
        if digits.len() > 4300 {
            return None;
        }
    }
    if !last_digit {
        return None;
    }
    let digits = digits.trim_start_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    json::parse(&format!(
        "{}{}",
        if negative && digits != "0" { "-" } else { "" },
        digits
    ))
    .ok()
}
