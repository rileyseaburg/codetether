//! POSIX TZ footer rules, with RFC 9636 signed transition-hour extensions.
use super::timezone::{Error, Offset};
use crate::timestamp::Timestamp;

#[derive(Debug)]
pub(super) struct Recurrence {
    standard: Offset,
    daylight: Option<(Offset, Rule, Rule)>,
}
#[derive(Debug)]
struct Rule {
    day: Day,
    seconds: i32,
}
#[derive(Debug)]
enum Day {
    Julian(i32),
    Ordinal(i32),
    Month { month: i32, week: i32, weekday: i32 },
}

impl Recurrence {
    pub(super) fn parse(text: &str, extended: bool) -> Result<Self, Error> {
        if text.len() > 1024 {
            return Err(Error::Invalid);
        }
        let mut input = Parser(text.as_bytes());
        input.name()?;
        let standard = Offset {
            seconds: -input.time(24, true)?,
            daylight: false,
        };
        if input.0.is_empty() {
            return Ok(Self {
                standard,
                daylight: None,
            });
        }
        input.name()?;
        let daylight = Offset {
            seconds: if input.0.first() == Some(&b',') {
                standard.seconds + 3600
            } else {
                -input.time(24, true)?
            },
            daylight: true,
        };
        // An omitted rule is implementation-defined. Never guess a locale's rules.
        input.expect(b',')?;
        let start = input.rule(extended)?;
        input.expect(b',')?;
        let end = input.rule(extended)?;
        if !input.0.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(Self {
            standard,
            daylight: Some((daylight, start, end)),
        })
    }

    pub(super) fn offsets(&self) -> impl Iterator<Item = i32> + '_ {
        std::iter::once(self.standard.seconds)
            .chain(self.daylight.as_ref().map(|(offset, _, _)| offset.seconds))
    }

    pub(super) fn offset_at(&self, unix: i64) -> Result<Offset, Error> {
        let Some((daylight, start, end)) = &self.daylight else {
            return Ok(self.standard);
        };
        // Match the application's supported Gregorian calendar; test integer
        // bounds before converting to f64 so distant i64 values cannot round in.
        if !(-62_135_596_800..253_402_300_800).contains(&unix) {
            return Err(Error::OutOfRange);
        }
        let year = i64::from(
            Timestamp::from_epoch_seconds(unix as f64)
                .map_err(|_| Error::OutOfRange)?
                .calendar_parts()[0],
        );
        let mut latest: Option<(i64, Offset)> = None;
        // Signed transition hours and offsets can cross a year boundary.
        for year in year - 1..=year + 1 {
            for (rule, before, after) in [
                (end, *daylight, self.standard),
                (start, self.standard, *daylight),
            ] {
                let at = rule.unix(year, before.seconds);
                if at <= unix
                    && latest.is_none_or(|(previous, offset)| {
                        at > previous || (at == previous && after.daylight && !offset.daylight)
                    })
                {
                    latest = Some((at, after));
                }
            }
        }
        latest.map(|(_, offset)| offset).ok_or(Error::OutOfRange)
    }
}

fn leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}
fn month_days(year: i64, month: i32) -> i64 {
    match month {
        2 => {
            if leap(year) {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
fn january_days(year: i64) -> i64 {
    let y = year - 1;
    y * 365 + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) - 719162
}
impl Rule {
    fn unix(&self, year: i64, before: i32) -> i64 {
        let january = january_days(year);
        let day = match self.day {
            Day::Ordinal(n) => i64::from(n),
            Day::Julian(n) => i64::from(n - 1) + i64::from(n >= 60 && leap(year)),
            Day::Month {
                month,
                week,
                weekday,
            } => {
                let preceding: i64 = (1..month).map(|m| month_days(year, m)).sum();
                let first_weekday = (january + preceding + 4).rem_euclid(7);
                let mut date =
                    (i64::from(weekday) - first_weekday).rem_euclid(7) + i64::from(week - 1) * 7;
                if date >= month_days(year, month) {
                    date -= 7;
                }
                preceding + date
            }
        };
        (january + day) * 86400 + i64::from(self.seconds) - i64::from(before)
    }
}

struct Parser<'a>(&'a [u8]);
impl Parser<'_> {
    fn expect(&mut self, byte: u8) -> Result<(), Error> {
        if self.0.first() != Some(&byte) {
            return Err(Error::Invalid);
        }
        self.0 = &self.0[1..];
        Ok(())
    }
    fn name(&mut self) -> Result<(), Error> {
        let quoted = self.0.first() == Some(&b'<');
        if quoted {
            self.0 = &self.0[1..];
        }
        let count = self
            .0
            .iter()
            .take_while(|&&b| {
                b.is_ascii_alphabetic() || (quoted && (b.is_ascii_digit() || b"+-".contains(&b)))
            })
            .count();
        if count < 3 {
            return Err(Error::Invalid);
        }
        self.0 = &self.0[count..];
        if quoted {
            self.expect(b'>')?;
        }
        Ok(())
    }
    fn number(&mut self, min: i32, max: i32) -> Result<i32, Error> {
        let count = self.0.iter().take_while(|b| b.is_ascii_digit()).count();
        if count == 0 || count > 3 {
            return Err(Error::Invalid);
        }
        let value = self.0[..count]
            .iter()
            .fold(0, |n, b| n * 10 + i32::from(b - b'0'));
        if !(min..=max).contains(&value) {
            return Err(Error::Invalid);
        }
        self.0 = &self.0[count..];
        Ok(value)
    }
    fn time(&mut self, max_hours: i32, signed: bool) -> Result<i32, Error> {
        let sign = match self.0.first() {
            Some(b'-') if signed => {
                self.0 = &self.0[1..];
                -1
            }
            Some(b'+') if signed => {
                self.0 = &self.0[1..];
                1
            }
            _ => 1,
        };
        let mut seconds = self.number(0, max_hours)? * 3600;
        if self.0.first() == Some(&b':') {
            self.0 = &self.0[1..];
            seconds += self.number(0, 59)? * 60;
            if self.0.first() == Some(&b':') {
                self.0 = &self.0[1..];
                seconds += self.number(0, 59)?;
            }
        }
        Ok(sign * seconds)
    }
    fn rule(&mut self, extended: bool) -> Result<Rule, Error> {
        let day = match self.0.first() {
            Some(b'J') => {
                self.0 = &self.0[1..];
                Day::Julian(self.number(1, 365)?)
            }
            Some(b'M') => {
                self.0 = &self.0[1..];
                let month = self.number(1, 12)?;
                self.expect(b'.')?;
                let week = self.number(1, 5)?;
                self.expect(b'.')?;
                let weekday = self.number(0, 6)?;
                Day::Month {
                    month,
                    week,
                    weekday,
                }
            }
            _ => Day::Ordinal(self.number(0, 365)?),
        };
        let seconds = if self.0.first() == Some(&b'/') {
            self.0 = &self.0[1..];
            self.time(if extended { 167 } else { 24 }, extended)?
        } else {
            7200
        };
        Ok(Rule { day, seconds })
    }
}
