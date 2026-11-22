use crate::json::Value;
fn number(value: &Value) -> Option<&str> {
    match value {
        Value::Number(number) => Some(number.as_str()),
        Value::Bool(true) => Some("1"),
        Value::Bool(false) => Some("0"),
        _ => None,
    }
}
fn float(text: &str) -> bool {
    text.contains(['.', 'e', 'E'])
}
fn integer(text: &str) -> &str {
    if text == "-0" { "0" } else { text }
}
fn numeric_equal(a: &str, b: &str) -> bool {
    match (float(a), float(b)) {
        (false, false) => integer(a) == integer(b),
        (true, true) => a.parse::<f64>().ok() == b.parse::<f64>().ok(),
        _ => {
            let (int, float) = if float(a) { (b, a) } else { (a, b) };
            let Ok(value) = float.parse::<f64>() else {
                return false;
            };
            // Comparing through f64 would round large Python integers and
            // incorrectly match nearby distinct IDs. Render the exact integral
            // float before comparing with the arbitrary-length JSON integer.
            value.is_finite()
                && value.fract() == 0.0
                && integer(int)
                    == if value == 0.0 {
                        "0".into()
                    } else {
                        format!("{value:.0}")
                    }
        }
    }
}
pub(super) fn equal(a: &Value, b: &Value) -> bool {
    if let (Some(a), Some(b)) = (number(a), number(b)) {
        return numeric_equal(a, b);
    }
    match (a, b) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| equal(value, other)))
        }
        _ => a == b,
    }
}
pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => {
            if float(n.as_str()) {
                n.as_str().parse::<f64>().is_ok_and(|value| value != 0.0)
            } else {
                integer(n.as_str()) != "0"
            }
        }
    }
}
