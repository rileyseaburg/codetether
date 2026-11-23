//! Microsecond timestamps matching the Python Task model's stored date forms.
mod calendar;
mod epoch;
mod parse;
use crate::json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

/// A validated wall-clock timestamp, retaining an optional explicit UTC offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timestamp {
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    micros: u32,
    offset_minutes: Option<i32>,
}

/// A date conversion failure without the source value or user content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimestampError;

impl Timestamp {
    /// Local civil components for internal scheduling. Callers normalize to UTC
    /// before using them for UTC schedules.
    pub(crate) fn calendar_parts(&self) -> [u32; 6] {
        [self.year, self.month, self.day, self.hour, self.minute, self.second]
    }

    /// Explicit seconds, without the model decoder's millisecond heuristic.
    /// Uses microsecond ties-to-even rounding like datetime.fromtimestamp.
    pub fn from_epoch_seconds(seconds: f64) -> Result<Self, TimestampError> {
        if !seconds.is_finite() || !(-62_135_596_800.0..253_402_300_800.0).contains(&seconds) {
            return Err(TimestampError);
        }
        let whole = seconds.floor();
        let micros = (whole as i128) * 1_000_000
            + ((seconds - whole) * 1_000_000.0).round_ties_even() as i128;
        let mut result = calendar::from_epoch_micros(micros)?;
        result.offset_minutes = Some(0);
        Ok(result)
    }
    /// Signed UTC elapsed time. Naive database timestamps are interpreted as UTC.
    /// Unlike compare_naive, this intentionally normalizes explicit offsets.
    pub fn elapsed_utc_micros(&self, earlier: &Self) -> i128 {
        calendar::utc_micros(self) - calendar::utc_micros(earlier)
    }

    /// Signed elapsed microseconds between naive wall-clock timestamps.
    pub fn elapsed_naive_micros(&self, earlier: &Self) -> Result<i128, TimestampError> {
        Ok(calendar::naive_micros(self)? - calendar::naive_micros(earlier)?)
    }
    /// Compare the naive UTC timestamps used by legacy login sessions.
    /// Mixing aware/naive timestamps is rejected, as with Python datetime.
    pub fn compare_naive(&self, other: &Self) -> Result<std::cmp::Ordering, TimestampError> {
        if self.offset_minutes.is_some() || other.offset_minutes.is_some() {
            return Err(TimestampError);
        }
        Ok((
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
            self.micros,
        )
            .cmp(&(
                other.year,
                other.month,
                other.day,
                other.hour,
                other.minute,
                other.second,
                other.micros,
            )))
    }
    /// Decode an ISO date/time or the Python model's numeric epoch forms.
    pub fn from_value(value: &Value) -> Result<Self, TimestampError> {
        match value {
            Value::String(value) => parse::parse(value),
            Value::Number(value) => epoch::number(value.as_str()),
            _ => Err(TimestampError),
        }
    }
    /// Current UTC wall time, without an offset, matching datetime.utcnow().
    pub fn now_naive_utc() -> Result<Self, TimestampError> {
        let micros = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(duration) => duration.as_micros() as i128,
            Err(error) => -(error.duration().as_micros() as i128),
        };
        let mut time = calendar::from_epoch_micros(micros)?;
        time.offset_minutes = None;
        Ok(time)
    }
    /// Python datetime.isoformat(): UTC is written as +00:00, if present.
    pub fn isoformat(&self) -> String {
        self.format(false)
    }
    /// Python's JSON datetime representation: explicit UTC is written as Z.
    pub fn json_string(&self) -> String {
        self.format(true)
    }
    fn format(&self, json: bool) -> String {
        let mut text = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        );
        if self.micros != 0 {
            text.push_str(&format!(".{:06}", self.micros));
        }
        if let Some(offset) = self.offset_minutes {
            if json && offset == 0 {
                text.push('Z');
            } else {
                text.push_str(&format!(
                    "{}{:02}:{:02}",
                    if offset < 0 { '-' } else { '+' },
                    offset.abs() / 60,
                    offset.abs() % 60
                ));
            }
        }
        text
    }
}
mod proto;
pub use proto::ProtoTimestamp;
