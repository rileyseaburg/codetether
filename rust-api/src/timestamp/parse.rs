use super::{Timestamp, TimestampError, calendar::month_days, epoch};

pub(super) fn parse(text: &str) -> Result<Timestamp, TimestampError> {
    let bytes = text.as_bytes();
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return epoch::decimal(text);
    }
    let mut parser = Parser { bytes, pos: 0 };
    let year = parser.digits(4)?;
    parser.expect(b'-')?;
    let month = parser.digits(2)?;
    parser.expect(b'-')?;
    let day = parser.digits(2)?;
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > month_days(year, month) {
        return Err(TimestampError);
    }
    let mut time = Timestamp {
        year,
        month,
        day,
        hour: 0,
        minute: 0,
        second: 0,
        micros: 0,
        offset_minutes: None,
    };
    if parser.pos == bytes.len() {
        return Ok(time);
    }
    if !matches!(parser.next(), Some(b'T' | b't' | b' ' | b'_')) {
        return Err(TimestampError);
    }
    time.hour = parser.digits(2)?;
    parser.expect(b':')?;
    time.minute = parser.digits(2)?;
    if parser.take(b':') {
        time.second = parser.digits(2)?;
        if parser.take(b'.') || parser.take(b',') {
            time.micros = parser.fraction()?;
        }
    }
    if time.hour > 23 || time.minute > 59 || time.second > 59 {
        return Err(TimestampError);
    }
    time.offset_minutes = parser.offset()?;
    if parser.pos != bytes.len() {
        return Err(TimestampError);
    }
    Ok(time)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl Parser<'_> {
    fn next(&mut self) -> Option<u8> {
        let value = self.bytes.get(self.pos).copied();
        if value.is_some() {
            self.pos += 1;
        }
        value
    }
    fn take(&mut self, byte: u8) -> bool {
        if self.bytes.get(self.pos) == Some(&byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, byte: u8) -> Result<(), TimestampError> {
        if self.take(byte) {
            Ok(())
        } else {
            Err(TimestampError)
        }
    }
    fn digits(&mut self, count: usize) -> Result<u32, TimestampError> {
        let mut value = 0;
        for _ in 0..count {
            let byte = self
                .next()
                .filter(u8::is_ascii_digit)
                .ok_or(TimestampError)?;
            value = value * 10 + u32::from(byte - b'0');
        }
        Ok(value)
    }
    fn fraction(&mut self) -> Result<u32, TimestampError> {
        let start = self.pos;
        let mut value = 0;
        while let Some(&byte) = self.bytes.get(self.pos).filter(|b| b.is_ascii_digit()) {
            if self.pos - start < 6 {
                value = value * 10 + u32::from(byte - b'0');
            }
            self.pos += 1;
        }
        let length = self.pos - start;
        if length == 0 {
            return Err(TimestampError);
        }
        for _ in length..6 {
            value *= 10;
        }
        Ok(value)
    }
    fn offset(&mut self) -> Result<Option<i32>, TimestampError> {
        if self.pos == self.bytes.len() {
            return Ok(None);
        }
        if self.take(b'Z') || self.take(b'z') {
            return Ok(Some(0));
        }
        let sign = match self.next() {
            Some(b'+') => 1,
            Some(b'-') => -1,
            _ => return Err(TimestampError),
        };
        let hour = self.digits(2)?;
        self.take(b':');
        let minute = self.digits(2)?;
        if hour > 23 || minute > 59 {
            return Err(TimestampError);
        }
        Ok(Some(sign * (hour * 60 + minute) as i32))
    }
}
