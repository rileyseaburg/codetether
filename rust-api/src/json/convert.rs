//! Primitive conversions that cannot create an invalid JSON number.
use super::{Number, Value};

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::Number(Number(value.to_string()))
    }
}

impl From<u64> for Value {
    fn from(value: u64) -> Self {
        Self::Number(Number(value.to_string()))
    }
}
