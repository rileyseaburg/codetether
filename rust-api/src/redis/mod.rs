//! RESP2 client for local Redis endpoints. No third-party client or TLS library.
mod connection;
mod protocol;
pub use connection::{Client, Endpoint, Subscription};
pub use protocol::{Reply, encode_command, read_reply};

/// Failures are redacted; commands, credentials and server payloads are omitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Unavailable,
    Protocol,
    Limit,
    Authentication,
    WrongType,
    Server,
    OutcomeUnknown,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Redis operation failed: {self:?}")
    }
}
impl std::error::Error for Error {}
