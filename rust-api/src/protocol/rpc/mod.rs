//! Root JSON-RPC request models and response formatting.
//!
//! Matches the models used by `server.py`, including omitted null top-level
//! response fields. This is distinct from the detailed A2A error formatter.
mod id;
mod request;
mod response;
pub mod tasks;
pub use id::RequestId;
pub use request::{Request, RequestError};
pub use response::Response;
