//! Tenant task metrics. Unknown metrics and missing rate samples fail explicitly.
use crate::json::{Object, Value};

pub(super) fn evaluate(
    config: Option<&Value>,
    pending: u64,
    stuck: u64,
    completed: u64,
    failed: u64,
) -> (&'static str, Value) {
    let result = (|| {
        let Some(Value::Object(config)) = config else {
            return Err("Invalid metric configuration");
        };
        if config.iter().any(|(key, _)| {
            !matches!(
                key.as_str(),
                "metric_name" | "threshold_min" | "threshold_max"
            )
        }) {
            return Err("Unknown metric configuration field");
        }
        let Some(Value::String(name)) = config.get("metric_name") else {
            return Err("Metric name is required");
        };
        let value = match name.as_str() {
            "pending_tasks" => pending as f64,
            "stuck_tasks" => stuck as f64,
            "error_rate" => {
                let samples = completed
                    .checked_add(failed)
                    .ok_or("Metric sample count overflow")?;
                if samples == 0 {
                    return Err("No terminal task samples");
                }
                failed as f64 / samples as f64
            }
            _ => return Err("Unknown metric"),
        };
        let bound = |key| match config.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => n
                .as_str()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map(Some)
                .ok_or("Invalid metric threshold"),
            _ => Err("Invalid metric threshold"),
        };
        let minimum = bound("threshold_min")?;
        let maximum = bound("threshold_max")?;
        if minimum.zip(maximum).is_some_and(|(min, max)| min > max) {
            return Err("Inverted metric thresholds");
        }
        let degraded =
            minimum.is_some_and(|min| value < min) || maximum.is_some_and(|max| value > max);
        let measured = match name.as_str() {
            "pending_tasks" => pending.into(),
            "stuck_tasks" => stuck.into(),
            _ => crate::json::parse(&value.to_string()).map_err(|_| "Invalid metric value")?,
        };
        Ok((
            if degraded { "degraded" } else { "healthy" },
            Value::Object(Object::from([
                ("metric_name".into(), Value::String(name.clone())),
                ("value".into(), measured),
            ])),
        ))
    })();
    result.unwrap_or_else(|error| {
        (
            "failed",
            Value::Object(Object::from([(
                "error".into(),
                Value::String(error.into()),
            )])),
        )
    })
}
