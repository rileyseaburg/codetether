use super::super::{ModelError, fields::error};
use crate::json::{self, Value};

/// Finite task progress bounded to the inclusive range 0..1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress(f64);
impl Progress {
    pub(super) fn parse(value: &Value) -> Result<Self, ModelError> {
        let number = match value {
            Value::Number(n) => n.as_str().parse::<f64>().ok(),
            Value::String(s) => string_number(s),
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
        .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
        .ok_or_else(|| error("progress", "expected number in 0..1"))?;
        Ok(Self(number))
    }
    /// Return validated progress for execution-state calculations.
    pub fn get(self) -> f64 {
        self.0
    }
    pub(super) fn to_value(self) -> Value {
        let mut text = format!("{:?}", self.0);
        if let Some((mantissa, exponent)) = text.split_once('e') {
            let exponent = exponent.parse::<i32>().expect("formatted float exponent");
            text = format!("{mantissa}e{exponent:+03}");
        }
        json::parse(&text).expect("finite progress")
    }
}

fn string_number(value: &str) -> Option<f64> {
    let value = value.trim();
    let bytes = value.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'_'
            && (index == 0
                || bytes[index - 1] == b'_'
                || index + 1 == bytes.len()
                || bytes[index + 1] == b'_')
        {
            return None;
        }
    }
    value.replace('_', "").parse().ok()
}
