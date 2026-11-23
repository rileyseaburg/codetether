//! Explicit transport contract; callers retry by relisting after uncertain writes.
use super::events::Event;
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unavailable,
    OutcomeUnknown,
}
pub struct Existing {
    pub external_id: String,
    pub sequence: u64,
}
pub trait Transport {
    /// Return the complete existing event set, or fail; never silently truncate.
    fn list(&mut self) -> Result<Vec<Existing>, Error>;
    /// Return success only after a confirmed append. Ambiguous failures stop publication.
    fn append(&mut self, sequence: u64, event: &Event) -> Result<(), Error>;
}
/// Reconcile against remote IDs and append only missing events in local order.
pub fn publish(transport: &mut impl Transport, events: &[Event]) -> Result<usize, Error> {
    if events.len() > 10000 {
        return Err(Error::Invalid);
    }
    let mut local = BTreeSet::new();
    if events
        .iter()
        .any(|e| e.external_id.is_empty() || !local.insert(&e.external_id))
    {
        return Err(Error::Invalid);
    }
    let existing = transport.list()?;
    if existing.len() > 100000 {
        return Err(Error::Invalid);
    }
    let mut seen = BTreeSet::new();
    let mut sequence = 0;
    let mut positions = BTreeSet::new();
    for event in existing {
        if event.external_id.is_empty()
            || event.sequence == 0
            || !positions.insert(event.sequence)
            || !seen.insert(event.external_id.clone())
        {
            return Err(Error::Invalid);
        }
        sequence = sequence.max(event.sequence);
        seen.insert(event.external_id);
    }
    let mut count = 0;
    for event in events {
        if seen.contains(&event.external_id) {
            continue;
        }
        sequence = sequence.checked_add(1).ok_or(Error::Invalid)?;
        transport.append(sequence, event)?;
        seen.insert(event.external_id.clone());
        count += 1;
    }
    Ok(count)
}
