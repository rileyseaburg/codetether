use super::{Timestamp, TimestampError};

pub(super) fn month_days(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}
fn days_before_year(year: i128) -> i128 {
    let previous = year - 1;
    previous * 365 + previous / 4 - previous / 100 + previous / 400
}
pub(super) fn from_epoch_micros(micros: i128) -> Result<Timestamp, TimestampError> {
    const DAY: i128 = 86_400_000_000;
    let mut days = micros.div_euclid(DAY) + days_before_year(1970);
    if days < 0 || days >= days_before_year(10000) {
        return Err(TimestampError);
    }
    let mut year = 1_u32;
    // Skip complete 400-year Gregorian cycles, then at most 399 year steps.
    year += (days / 146097) as u32 * 400;
    days %= 146097;
    loop {
        let length = 337 + month_days(year, 2);
        if days < i128::from(length) {
            break;
        }
        days -= i128::from(length);
        year += 1;
    }
    let mut month = 1;
    while days >= i128::from(month_days(year, month)) {
        days -= i128::from(month_days(year, month));
        month += 1;
    }
    let day_micros = micros.rem_euclid(DAY);
    let seconds = (day_micros / 1_000_000) as u32;
    Ok(Timestamp {
        year,
        month,
        day: days as u32 + 1,
        hour: seconds / 3600,
        minute: seconds % 3600 / 60,
        second: seconds % 60,
        micros: (day_micros % 1_000_000) as u32,
        offset_minutes: Some(0),
    })
}

pub(super) fn naive_micros(time: &Timestamp) -> Result<i128, TimestampError> {
    if time.offset_minutes.is_some() {
        return Err(TimestampError);
    }
    Ok(wall_micros(time))
}

pub(super) fn utc_micros(time: &Timestamp) -> i128 {
    wall_micros(time) - i128::from(time.offset_minutes.unwrap_or(0)) * 60_000_000
}

fn wall_micros(time: &Timestamp) -> i128 {
    let mut days = days_before_year(i128::from(time.year));
    for month in 1..time.month {
        days += i128::from(month_days(time.year, month));
    }
    days += i128::from(time.day - 1);
    (((days * 24 + i128::from(time.hour)) * 60 + i128::from(time.minute)) * 60
        + i128::from(time.second))
        * 1_000_000
        + i128::from(time.micros)
}
