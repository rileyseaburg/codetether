//! Transaction sequencing for idempotent usage recording. All callers that
//! charge the same tenant must adopt this protocol before runtime cutover.
use super::TokenCounts;
use crate::json::{Object, Value};
pub mod sql;
pub const LOCK_SQL: &str = include_str!("../../sql/lock_usage_owner.sql");
pub const FIND_SQL: &str = include_str!("../../sql/find_usage.sql");

/// Decode at most one stored usage. Balance/limit reflect the current locked
/// tenant state; the historical charge amount and usage ID remain unchanged.
pub fn decode_existing(rows: &[Object]) -> Result<Option<Existing>, Error> {
    let row = match rows {
        [] => return Ok(None),
        [row] => row,
        _ => return Err(Error::Conflict),
    };
    let text = |key| match row.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        _ => Err(Error::InvalidReceipt),
    };
    let integer = |key| match row.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<i64>().map_err(|_| Error::InvalidReceipt),
        _ => Err(Error::InvalidReceipt),
    };
    let count = |key| -> Result<u32, Error> {
        let n = integer(key)?;
        if !(0..=i64::from(i32::MAX)).contains(&n) {
            return Err(Error::InvalidReceipt);
        }
        Ok(n as u32)
    };
    let receipt = Receipt {
        usage_id: integer("usage_id")?,
        cost_micro_cents: integer("cost_micro_cents")?,
        remaining_balance_micro_cents: integer("remaining_balance_micro_cents")?,
        over_limit: match row.get("over_limit") {
            Some(Value::Bool(b)) => *b,
            _ => return Err(Error::InvalidReceipt),
        },
    };
    if receipt.usage_id <= 0 || receipt.cost_micro_cents < 0 {
        return Err(Error::InvalidReceipt);
    }
    Ok(Some(Existing {
        request: Request {
            tenant: text("tenant_id")?,
            session: text("session_id")?,
            message: text("message_id")?,
            provider: text("provider")?,
            model: text("model")?,
            counts: TokenCounts {
                input_tokens: count("input_tokens")?,
                output_tokens: count("output_tokens")?,
                reasoning_tokens: count("reasoning_tokens")?,
                cache_read_tokens: count("cache_read_tokens")?,
                cache_write_tokens: count("cache_write_tokens")?,
            },
        },
        receipt,
    }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub tenant: String,
    pub session: String,
    pub message: String,
    pub provider: String,
    pub model: String,
    pub counts: TokenCounts,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub usage_id: i64,
    pub cost_micro_cents: i64,
    pub remaining_balance_micro_cents: i64,
    pub over_limit: bool,
}
pub struct Existing {
    pub request: Request,
    pub receipt: Receipt,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRequest,
    Forbidden,
    Unavailable,
    OutcomeUnknown,
    Conflict,
    InvalidReceipt,
}
pub trait Transaction {
    /// Lock the tenant billing row, then recheck the session/message ownership.
    /// Hold that lock through commit. Begin with READ COMMITTED isolation so the
    /// subsequent lookup sees any charge committed while waiting for the lock.
    fn lock_and_authorize(&mut self, request: &Request) -> Result<(), Error>;
    /// Query by tenant + session + message, after locking. Return Conflict for
    /// multiple legacy rows. Include recorded counts and model, not input data.
    fn existing(&mut self, request: &Request) -> Result<Option<Existing>, Error>;
    /// Invoke record_token_usage once, on this same connection/transaction.
    fn charge(&mut self, request: &Request) -> Result<Receipt, Error>;
    /// Confirm commit before returning success. Connection loss during commit
    /// must produce OutcomeUnknown. Drop must roll back any uncommitted work.
    fn commit(self) -> Result<(), Error>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub receipt: Receipt,
    pub reused: bool,
}
/// No automatic retry, including unknown commit outcomes. Reconciliation may
/// submit the same key through a fresh authorized transaction to find its row.
pub fn record(mut transaction: impl Transaction, request: &Request) -> Result<Recorded, Error> {
    if [
        &request.tenant,
        &request.session,
        &request.message,
        &request.provider,
        &request.model,
    ]
    .iter()
    .any(|s| s.is_empty())
        || !request.counts.recordable()
        || [
            request.counts.input_tokens,
            request.counts.output_tokens,
            request.counts.reasoning_tokens,
            request.counts.cache_read_tokens,
            request.counts.cache_write_tokens,
        ]
        .iter()
        .any(|n| *n > i32::MAX as u32)
    {
        return Err(Error::InvalidRequest);
    }
    transaction.lock_and_authorize(request)?;
    let (receipt, reused) = match transaction.existing(request)? {
        Some(existing) if existing.request == *request => (existing.receipt, true),
        Some(_) => return Err(Error::Conflict),
        None => (transaction.charge(request)?, false),
    };
    if receipt.usage_id <= 0 || receipt.cost_micro_cents < 0 {
        return Err(Error::InvalidReceipt);
    }
    transaction.commit()?;
    Ok(Recorded { receipt, reused })
}
