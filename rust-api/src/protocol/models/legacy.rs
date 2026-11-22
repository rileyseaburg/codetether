//! Compatibility with Part._accept_legacy_format, not a general Python runtime.
use super::{ModelError, legacy_printable::NONPRINTING};
use crate::json::{Object, Value};
use std::fmt::Write;

pub(super) fn normalize(fields: &Object) -> Result<Object, ModelError> {
    if fields.contains_key("kind") {
        return Ok(fields.clone());
    }
    let Some(Value::String(kind)) = fields.get("type") else {
        return Ok(fields.clone());
    };
    let Some(content) = fields.get("content").filter(|v| !matches!(v, Value::Null)) else {
        return Ok(fields.clone());
    };
    if kind.is_empty() {
        return Ok(fields.clone());
    }
    let (field, value) = match kind.as_str() {
        "data" => ("data", content.clone()),
        "file" => (
            "file",
            match content {
                Value::Object(_) => content.clone(),
                _ => Value::Object(Object::from([("uri".into(), Value::String(text(content)))])),
            },
        ),
        _ => ("text", Value::String(text(content))),
    };
    Ok(Object::from([
        ("kind".into(), Value::String(kind.clone())),
        (field.into(), value),
        (
            "metadata".into(),
            fields.get("metadata").cloned().unwrap_or(Value::Null),
        ),
    ]))
}

pub(crate) fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        _ => repr(value),
    }
}

fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(value) => if *value { "True" } else { "False" }.into(),
        Value::String(value) => quoted(value),
        Value::Number(number) => {
            let value = number.as_str();
            if !value.contains(['.', 'e', 'E']) {
                return if value == "-0" {
                    "0".into()
                } else {
                    value.into()
                };
            }
            let value = format!("{:?}", value.parse::<f64>().expect("validated JSON number"));
            if let Some((mantissa, exponent)) = value.split_once('e') {
                let exponent = exponent.parse::<i32>().expect("formatted float exponent");
                format!("{mantissa}e{exponent:+03}")
            } else {
                value
            }
        }
        Value::Array(values) => format!(
            "[{}]",
            values.iter().map(repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(values) => format!(
            "{{{}}}",
            values
                .iter()
                .map(|(k, v)| format!("{}: {}", quoted(k), repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn quoted(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            ch if NONPRINTING
                .binary_search_by(|&(start, end)| {
                    if end < ch as u32 {
                        std::cmp::Ordering::Less
                    } else if start > ch as u32 {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .is_ok() =>
            {
                let scalar = ch as u32;
                if scalar <= 0xff {
                    write!(out, "\\x{scalar:02x}").expect("String write");
                } else if scalar <= 0xffff {
                    write!(out, "\\u{scalar:04x}").expect("String write");
                } else {
                    write!(out, "\\U{scalar:08x}").expect("String write");
                }
            }
            ch => out.push(ch),
        }
    }
    out.push(quote);
    out
}
