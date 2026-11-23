//! Bounded legacy Python input conversion shared by migration components.
mod decimal;
use crate::json::{self, Value};
fn whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}
pub(crate) fn parse_integer(text: &str) -> Option<Value> {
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

pub(crate) fn decimal_digit(ch: char) -> Option<u8> {
    decimal::ZEROES.iter().find_map(|zero| {
        let value = (ch as u32).wrapping_sub(*zero);
        (value < 10).then_some(value as u8)
    })
}
