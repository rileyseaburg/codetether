//! Bounded automatic delivery of durable, previously unattempted conversions.
use super::{
    Transaction,
    conversion_delivery::{self, Outcome, Sender, Target},
    execution_claim::{Error, command, rows, text},
    usage::Config,
};
use crate::{json::Value, timestamp::Timestamp};
#[derive(Debug, Default)]
pub struct Report {
    pub delivered: u64,
    pub rejected: u64,
    pub skipped: u64,
    pub halted: Option<String>,
}
/// Checks live authorization before reading, before claims, and immediately
/// before each external send. Durable delivery receipts prevent silent replay.
pub fn batch(
    config: &Config,
    now: &Timestamp,
    sender: &mut impl Sender,
    mut check: impl FnMut() -> Result<(), Error>,
) -> Result<Report, Error> {
    check()?;
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let candidates = rows(
        &mut conn,
        include_str!("../../sql/conversion_retry.sql"),
        &[Some(&now.isoformat())],
    )?;
    command(&mut conn, "ROLLBACK", Transaction::Idle)?;
    drop(conn);
    let mut report = Report::default();
    for candidate in candidates {
        let id = text(&candidate, "id")?.ok_or(Error::Invalid)?;
        for (key, target) in [("funnel", Target::Funnel), ("google", Target::Google)] {
            if candidate.get(key) != Some(&Value::Bool(true)) {
                continue;
            }
            check()?;
            struct Guarded<'a, S, F> {
                sender: &'a mut S,
                check: &'a mut F,
                error: Option<Error>,
            }
            impl<S: Sender, F: FnMut() -> Result<(), Error>> Sender for Guarded<'_, S, F> {
                fn send(&mut self, target: Target, body: &Value) -> Outcome {
                    if let Err(e) = (self.check)() {
                        self.error = Some(e);
                        return Outcome::Unknown;
                    }
                    self.sender.send(target, body)
                }
            }
            let mut guarded = Guarded {
                sender,
                check: &mut check,
                error: None,
            };
            let outcome = conversion_delivery::deliver(config, id, target, now, &mut guarded);
            if let Some(error) = guarded.error {
                return Err(error);
            }
            match outcome {
                Ok(Outcome::Delivered) => report.delivered += 1,
                Ok(Outcome::Rejected) => report.rejected += 1,
                Ok(Outcome::Skipped | Outcome::AlreadyAttempted) => report.skipped += 1,
                Ok(Outcome::Unknown) | Err(Error::OutcomeUnknown) => {
                    report.halted = Some(id.into());
                    return Ok(report);
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(report)
}
