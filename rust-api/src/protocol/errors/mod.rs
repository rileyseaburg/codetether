//! Detailed A2A errors. Root JSON-RPC envelopes are a separate contract.
mod format;
mod kind;
mod value;
pub use kind::ErrorKind;

use crate::json::Value;

/// An error after domain-specific context has been attached.
///
/// Domain code chooses the message and data; these formatters preserve them.
/// Exception text and tracebacks must not be attached by generic API handlers.
#[derive(Clone, Debug, PartialEq)]
pub struct ProtocolError {
    pub kind: ErrorKind,
    pub message: String,
    pub data: Option<Value>,
    pub task_id: Option<String>,
}

impl ProtocolError {
    /// Construct an error using the class-level default for absent/empty messages.
    pub fn new(kind: ErrorKind, message: Option<String>) -> Self {
        Self {
            kind,
            message: message
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| kind.default_message().to_owned()),
            data: None,
            task_id: None,
        }
    }
}

/// A transport-independent response, to be written by the HTTP layer.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Value,
}
