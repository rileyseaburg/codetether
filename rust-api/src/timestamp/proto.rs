//! Nanosecond RFC 3339 timestamps for protobuf JSON wire values.
use super::{TimestampError, calendar, parse};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtoTimestamp(String);
impl ProtoTimestamp {
    /// Existing naive database timestamps are UTC, as in elapsed_utc_micros.
    pub fn from_stored(value: &super::Timestamp) -> Result<Self, TimestampError> {
        let mut text = value.json_string();
        if value.offset_minutes.is_none() {
            text.push('Z');
        }
        Self::parse(&text)
    }
    pub fn parse(text: &str) -> Result<Self, TimestampError> {
        if !text.is_ascii() || text.len() < 20 {
            return Err(TimestampError);
        }
        let bytes = text.as_bytes();
        if bytes[10] != b'T' || bytes[13] != b':' || bytes[16] != b':' {
            return Err(TimestampError);
        }
        let mut end = 19;
        let mut nanos = 0_u32;
        if bytes.get(end) == Some(&b'.') {
            end += 1;
            let start = end;
            while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                if end - start == 9 {
                    return Err(TimestampError);
                }
                nanos = nanos * 10 + u32::from(bytes[end] - b'0');
                end += 1;
            }
            let length = end - start;
            if length == 0 {
                return Err(TimestampError);
            }
            nanos *= 10_u32.pow((9 - length) as u32);
        }
        let zone = &text[end..];
        if zone != "Z"
            && !(zone.len() == 6
                && matches!(zone.as_bytes()[0], b'+' | b'-')
                && zone.as_bytes()[3] == b':')
        {
            return Err(TimestampError);
        }
        let base = parse::parse(&format!("{}{}", &text[..19], zone))?;
        let epoch = parse::parse("1970-01-01T00:00:00Z")?;
        let utc = calendar::from_epoch_micros(
            calendar::utc_micros(&base) - calendar::utc_micros(&epoch),
        )?;
        let mut output = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second
        );
        if nanos != 0 {
            let digits = if nanos.is_multiple_of(1_000_000) {
                3
            } else if nanos.is_multiple_of(1_000) {
                6
            } else {
                9
            };
            output.push('.');
            output.push_str(&format!("{nanos:09}")[..digits]);
        }
        output.push('Z');
        Ok(Self(output))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl Ord for ProtoTimestamp {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        fn key(value: &str) -> (&str, u32) {
            let nanos = value[19..]
                .strip_prefix('.')
                .map(|s| {
                    let fraction = s.trim_end_matches('Z');
                    fraction.parse::<u32>().unwrap_or(0) * 10_u32.pow((9 - fraction.len()) as u32)
                })
                .unwrap_or(0);
            (&value[..19], nanos)
        }
        key(&self.0).cmp(&key(&other.0))
    }
}
impl PartialOrd for ProtoTimestamp {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
