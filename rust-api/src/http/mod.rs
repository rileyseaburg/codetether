//! Bounded HTTP/1 transport for the Rust API, without external dependencies.
//! Each connection serves one request and explicitly closes afterwards.
mod chunked;
pub mod client;
pub mod events;
pub mod download;
pub mod event_decoder;
mod fields;
pub mod replay;
mod request;
mod response;
mod server;
pub mod worker_streams;
pub mod board_streams;
pub use request::{Header, Request, read_request};
pub use response::{Response, write_response};
pub use server::{ServerConfig, serve};
/// Buffered HTTP, finite file downloads, or connection-close framed SSE.
/// Response framing does not imply authorization.
pub enum Outgoing {
    Buffered(Response),
    Download(download::Download),
    Events(events::EventStream),
}
impl From<Response> for Outgoing {
    fn from(response: Response) -> Self {
        Self::Buffered(response)
    }
}
use std::io;

pub(super) const MAX_LINE: usize = 8192;
pub(super) const MAX_HEAD: usize = 32768;
pub(super) const MAX_HEADERS: usize = 100;
pub(super) const MAX_BODY: usize = 1024 * 1024;

/// A transport rejection with no request contents attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BadRequest,
    HeaderTooLarge,
    PayloadTooLarge,
    UnsupportedCoding,
    UnsupportedVersion,
    Timeout,
    ExpectationFailed,
}
impl Error {
    /// HTTP status for a rejected message; the connection is always closed.
    pub fn status(self) -> u16 {
        match self {
            Self::BadRequest => 400,
            Self::HeaderTooLarge => 431,
            Self::PayloadTooLarge => 413,
            Self::UnsupportedCoding => 501,
            Self::UnsupportedVersion => 505,
            Self::Timeout => 408,
            Self::ExpectationFailed => 417,
        }
    }
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Self::Timeout,
            _ => Self::BadRequest,
        }
    }
}

pub mod form;