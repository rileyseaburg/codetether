use super::{Timestamp, TimestampError, calendar::from_epoch_micros};
const CUTOFF: i128 = 20_000_000_000;

fn integer_micros(value: i128) -> Result<i128, TimestampError> {
    value
        .checked_mul(if value.abs() > CUTOFF {
            1000
        } else {
            1_000_000
        })
        .ok_or(TimestampError)
}

pub(super) fn number(text: &str) -> Result<Timestamp, TimestampError> {
    if !text.contains(['.', 'e', 'E']) {
        let value = text.parse::<i128>().map_err(|_| TimestampError)?;
        if value == i128::MIN {
            return Err(TimestampError);
        }
        return from_epoch_micros(integer_micros(value)?);
    }
    let value = text.parse::<f64>().map_err(|_| TimestampError)?;
    if !value.is_finite() || value.abs() > 1e15 {
        return Err(TimestampError);
    }
    // Preserve the reference model's numeric-float path, including negative
    // fractional epochs. Its string epoch path uses signed decimal fractions.
    let base = integer_micros(value.floor() as i128)?;
    let scale = if value.abs() > CUTOFF as f64 {
        1000.0
    } else {
        1_000_000.0
    };
    let fractional = (value.abs().fract() * scale).round() as i128;
    from_epoch_micros(base + fractional)
}

pub(super) fn decimal(text: &str) -> Result<Timestamp, TimestampError> {
    let (negative, text) = if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else {
        (false, text.strip_prefix('+').unwrap_or(text))
    };
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() && fraction.is_empty() {
        return Err(TimestampError);
    }
    if !whole
        .bytes()
        .chain(fraction.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return Err(TimestampError);
    }
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<i128>().map_err(|_| TimestampError)?
    };
    if whole > 1_000_000_000_000_000 {
        return Err(TimestampError);
    }
    let fractional = format!("0.{fraction}")
        .parse::<f64>()
        .map_err(|_| TimestampError)?;
    let scale = if whole > CUTOFF || (whole == CUTOFF && fractional > 0.0) {
        1000
    } else {
        1_000_000
    };
    let micros = whole * scale + (fractional * scale as f64).round() as i128;
    from_epoch_micros(if negative { -micros } else { micros })
}
