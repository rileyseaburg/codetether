//! Bounded JSON decoding and lossless number encoding for API contracts.
//!
//! Duplicate object keys are rejected to avoid ambiguous authorization inputs.
//! Errors contain positions and static descriptions, never request contents.
mod convert;
mod encode;
mod number;
mod parser;
mod string;

use std::collections::BTreeMap;

/// A JSON value. Objects use deterministic key ordering when encoded.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

/// A validated JSON number, preserved exactly without floating-point rounding.
#[derive(Clone, Debug, PartialEq)]
pub struct Number(String);

impl Number {
    /// Return the original, syntactically validated number.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A decoding failure that does not disclose request data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// Byte offset into the supplied UTF-8 input.
    pub offset: usize,
    /// Static failure description.
    pub reason: &'static str,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JSON error at byte {}: {}", self.offset, self.reason)
    }
}
impl std::error::Error for Error {}

/// Parse a UTF-8 JSON document, bounded to 1 MiB and 64 nested containers.
pub fn parse(input: &str) -> Result<Value, Error> {
    parser::parse(input)
}

/// Encode a JSON value with escaped strings and exact numeric spelling.
pub fn encode(value: &Value) -> String {
    encode::encode(value)
}
