//! Deterministic five-field cron schedules; no shell commands or random extensions.
//! Syntax follows Cronie's crontab(5). Supports UTC and system named timezones.
use crate::timestamp::Timestamp;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidExpression,
    NoOccurrence,
    Timezone(super::timezone::Error),
}
#[derive(Clone, Debug)]
struct Field {
    bits: u64,
    wildcard: bool,
}
impl Field {
    fn has(&self, value: u32) -> bool {
        self.bits & (1_u64 << value) != 0
    }
    fn parse(text: &str, min: u32, max: u32, names: &[&str]) -> Result<Self, Error> {
        let mut bits = 0;
        for item in text.split(',') {
            let (range, step) = if let Some((range, step)) = item.split_once('/') {
                let step = number(step, &[], 0)?;
                if step == 0 {
                    return Err(Error::InvalidExpression);
                }
                (range, step)
            } else {
                (item, 1)
            };
            let (start, end) = if range == "*" {
                (min, max)
            } else if let Some((start, end)) = range.split_once('-') {
                (number(start, names, min)?, number(end, names, min)?)
            } else {
                if item.contains('/') {
                    return Err(Error::InvalidExpression);
                }
                let n = number(range, names, min)?;
                (n, n)
            };
            if start < min || end > max || start > end {
                return Err(Error::InvalidExpression);
            }
            for n in (start..=end).step_by(step as usize) {
                bits |= 1_u64 << n;
            }
        }
        if bits == 0 {
            return Err(Error::InvalidExpression);
        }
        Ok(Self {
            bits,
            wildcard: text.contains('*'),
        })
    }
}
fn number(text: &str, names: &[&str], base: u32) -> Result<u32, Error> {
    if let Some(index) = names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(text))
    {
        return Ok(index as u32 + base);
    }
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::InvalidExpression);
    }
    text.parse().map_err(|_| Error::InvalidExpression)
}
#[derive(Clone, Debug)]
pub struct Schedule {
    minute: Field,
    hour: Field,
    day: Field,
    month: Field,
    weekday: Field,
}
impl Schedule {
    pub fn parse(expression: &str) -> Result<Self, Error> {
        if expression.len() > 1024 {
            return Err(Error::InvalidExpression);
        }
        let expression = match expression.trim() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            expression => expression,
        };
        let fields = expression.split_ascii_whitespace().collect::<Vec<_>>();
        let [minute, hour, day, month, weekday] = fields.as_slice() else {
            return Err(Error::InvalidExpression);
        };
        let mut weekday = Field::parse(
            weekday,
            0,
            7,
            &["sun", "mon", "tue", "wed", "thu", "fri", "sat"],
        )?;
        if weekday.has(7) {
            weekday.bits |= 1;
        }
        Ok(Self {
            minute: Field::parse(minute, 0, 59, &[])?,
            hour: Field::parse(hour, 0, 23, &[])?,
            day: Field::parse(day, 1, 31, &[])?,
            month: Field::parse(
                month,
                1,
                12,
                &[
                    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov",
                    "dec",
                ],
            )?,
            weekday,
        })
    }
    /// First occurrence in a named zone, returned as UTC. Missing local times
    /// are skipped; both occurrences of a repeated local time are eligible.
    /// Enumerating local candidates avoids minute-by-minute scans over years.
    pub fn next_in_zone(
        &self,
        after: &Timestamp,
        zone: &super::timezone::Zone,
    ) -> Result<Timestamp, Error> {
        let epoch = Timestamp::from_epoch_seconds(0.0).map_err(|_| Error::NoOccurrence)?;
        let after_micros = after.elapsed_utc_micros(&epoch);
        let offsets = zone.offsets();
        let (&minimum, &maximum) = offsets
            .first()
            .zip(offsets.last())
            .ok_or(Error::NoOccurrence)?;
        // Every possible UTC candidate is wall time minus one of these offsets.
        let first_day = ((after_micros.div_euclid(1_000_000) + i128::from(minimum))
            .div_euclid(86400))
        .max(-719162);
        let mut best: Option<i128> = None;
        for day_index in first_day..=first_day + 146097 {
            let wall_start = day_index * 86400;
            if best.is_some_and(|best| wall_start - i128::from(maximum) > best) {
                break;
            }
            let Ok(midnight) = Timestamp::from_epoch_seconds(wall_start as f64) else {
                break;
            };
            let [_, month, day, _, _, _] = midnight.calendar_parts();
            if !self.matches_day(month, day, (day_index + 4).rem_euclid(7) as u32) {
                continue;
            }
            for hour in (0..24).filter(|&hour| self.hour.has(hour)) {
                for minute in (0..60).filter(|&minute| self.minute.has(minute)) {
                    let wall = wall_start + i128::from(hour * 3600 + minute * 60);
                    for &offset in &offsets {
                        let utc = wall - i128::from(offset);
                        if utc * 1_000_000 <= after_micros || best.is_some_and(|best| utc >= best) {
                            continue;
                        }
                        let actual = zone.offset_at(utc as i64).map_err(Error::Timezone)?;
                        if actual.seconds == offset {
                            best = Some(utc);
                        }
                    }
                }
            }
        }
        best.and_then(|utc| Timestamp::from_epoch_seconds(utc as f64).ok())
            .ok_or(Error::NoOccurrence)
    }

    fn matches_day(&self, month: u32, day: u32, weekday: u32) -> bool {
        self.month.has(month)
            && if self.day.wildcard || self.weekday.wildcard {
                self.day.has(day) && self.weekday.has(weekday)
            } else {
                self.day.has(day) || self.weekday.has(weekday)
            }
    }

    /// First UTC minute strictly after the input, normalizing any explicit offset.
    /// Search is bounded by one complete Gregorian 400-year cycle, or year 9999.
    /// Impossible calendars return NoOccurrence rather than an invented date.
    pub fn next_utc(&self, after: &Timestamp) -> Result<Timestamp, Error> {
        let epoch = Timestamp::from_epoch_seconds(0.0).map_err(|_| Error::NoOccurrence)?;
        let first_minute = after.elapsed_utc_micros(&epoch).div_euclid(60_000_000) + 1;
        let first_day = first_minute.div_euclid(1440);
        for day_index in first_day..=first_day + 146097 {
            let midnight = Timestamp::from_epoch_seconds((day_index * 86400) as f64)
                .map_err(|_| Error::NoOccurrence)?;
            let [_, month, day, _, _, _] = midnight.calendar_parts();
            let weekday = (day_index + 4).rem_euclid(7) as u32;
            if !self.matches_day(month, day, weekday) {
                continue;
            }
            for hour in 0..24 {
                if !self.hour.has(hour) {
                    continue;
                }
                for minute in 0..60 {
                    if !self.minute.has(minute) {
                        continue;
                    }
                    let candidate = day_index * 1440 + i128::from(hour * 60 + minute);
                    if candidate >= first_minute {
                        return Timestamp::from_epoch_seconds((candidate * 60) as f64)
                            .map_err(|_| Error::NoOccurrence);
                    }
                }
            }
        }
        Err(Error::NoOccurrence)
    }
}
