//! Exact ProtoJSON nonnegative integer parsing without floating-point rounding.
pub(super) fn nonnegative_i32(text: &str) -> Option<i32> {
    if !matches!(
        crate::json::parse(text).ok()?,
        crate::json::Value::Number(_)
    ) {
        return None;
    }
    let (mantissa, exponent) = text
        .split_once(['e', 'E'])
        .map_or(Some((text, 0)), |(m, e)| {
            e.parse::<i32>().ok().map(|e| (m, e))
        })?;
    let negative = mantissa.starts_with('-');
    let mantissa = mantissa.trim_start_matches('-');
    let fraction = mantissa.split_once('.').map_or(0, |(_, f)| f.len());
    let digits = mantissa.replace('.', "");
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some(0);
    }
    if negative {
        return None;
    }
    let scale = i64::from(exponent) - i64::try_from(fraction).ok()?;
    let mut integer = digits.to_owned();
    if scale >= 0 {
        if i64::try_from(integer.len()).ok()? + scale > 10 {
            return None;
        }
        integer.extend(std::iter::repeat_n('0', scale as usize));
    } else {
        let remove = usize::try_from(-scale).ok()?;
        if remove >= integer.len() || !integer[integer.len() - remove..].bytes().all(|b| b == b'0')
        {
            return None;
        }
        integer.truncate(integer.len() - remove);
    }
    integer.parse().ok()
}
