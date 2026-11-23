//! Token usage normalization. No prices, balance mutations, or Stripe calls are
//! performed here. Counts fit the existing PostgreSQL INTEGER parameters.
use crate::json::{Object, Value};
pub mod budget;
pub mod stripe_sessions;
pub mod meter;
pub mod usage;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenCounts {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub reasoning_tokens: u32,
    pub cache_read_tokens: u32,
    pub cache_write_tokens: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidCount;
impl TokenCounts {
    pub fn from_object(data: &Object) -> Result<Self, InvalidCount> {
        let (cache_read_tokens, cache_write_tokens) = match data.get("cache") {
            Some(Value::Object(cache)) => (count(cache.get("read"))?, count(cache.get("write"))?),
            _ => (
                first(data, &["cache_read_tokens", "cacheReadTokens"])?,
                first(data, &["cache_write_tokens", "cacheWriteTokens"])?,
            ),
        };
        Ok(Self {
            input_tokens: first(data, &["input", "input_tokens", "inputTokens"])?,
            output_tokens: first(data, &["output", "output_tokens", "outputTokens"])?,
            reasoning_tokens: first(data, &["reasoning", "reasoning_tokens", "reasoningTokens"])?,
            cache_read_tokens,
            cache_write_tokens,
        })
    }
    pub fn total(&self) -> u64 {
        u64::from(self.input_tokens)
            + u64::from(self.output_tokens)
            + u64::from(self.reasoning_tokens)
    }
    /// Matches the current service's eligibility rule: cache-write-only usage
    /// is not recorded. Changing that billing rule requires a separate change.
    pub fn recordable(&self) -> bool {
        self.total() > 0 || self.cache_read_tokens > 0
    }
}
fn first(data: &Object, keys: &[&str]) -> Result<u32, InvalidCount> {
    count(
        keys.iter()
            .filter_map(|key| data.get(*key))
            .find(|v| **v != Value::Null),
    )
}
fn count(value: Option<&Value>) -> Result<u32, InvalidCount> {
    match value {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u32>()
            .ok()
            .filter(|v| *v <= i32::MAX as u32)
            .ok_or(InvalidCount),
        _ => Err(InvalidCount),
    }
}

pub mod invoices;

pub mod subscription;
