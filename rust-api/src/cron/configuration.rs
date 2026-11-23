//! Validate an explicit stored cron trigger and compute its next UTC occurrence.
use super::{
    schedule::{Error, Schedule},
    timezone::Zone,
};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};

pub fn next_run(config: &Object, now: &Timestamp) -> Result<Timestamp, Error> {
    if config
        .iter()
        .any(|(key, _)| !matches!(key.as_str(), "cron_expression" | "timezone"))
    {
        return Err(Error::InvalidExpression);
    }
    let Some(Value::String(expression)) = config.get("cron_expression") else {
        return Err(Error::InvalidExpression);
    };
    let zone = match config.get("timezone") {
        None => "UTC",
        Some(Value::String(zone)) => zone,
        _ => return Err(Error::InvalidExpression),
    };
    let schedule = Schedule::parse(expression)?;
    if zone == "UTC" {
        schedule.next_utc(now)
    } else {
        schedule.next_in_zone(now, &Zone::system(zone).map_err(Error::Timezone)?)
    }
}
