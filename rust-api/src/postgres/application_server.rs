//! HTTP hosting for the shared application runtime. Credential verification is
//! supplied by the owner of the runtime, never inferred from request headers.
use super::conversation_runtime::{Authenticate, Runtime};
use crate::{
    http::{self, Outgoing, Request, Response, ServerConfig},
    timestamp::Timestamp,
};
use std::{
    io,
    net::TcpListener,
    sync::{Arc, atomic::AtomicBool},
};

impl<A: Authenticate> Runtime<A> {
    /// Dispatch both streaming and buffered APIs, with the same probe and
    /// not-found responses as the executable. The timestamp must come from a
    /// trusted server clock; it must not come from a request field.
    pub fn respond(&self, request: Request, now: &Timestamp) -> Outgoing {
        self.handle_outgoing(&request, now)
            .unwrap_or_else(|| crate::app::handle(request).into())
    }
}

impl<A: Authenticate + Send + Sync + 'static> Runtime<A> {
    /// Own the application and serve until shutdown, draining HTTP and SSE
    /// workers before dropping background services. Migrations and credential
    /// provider initialization must complete before this method is called.
    /// This is an internal cleartext listener; external TLS is not provided.
    pub fn serve(
        self,
        listener: TcpListener,
        config: ServerConfig,
        shutdown: Arc<AtomicBool>,
    ) -> io::Result<()> {
        if !listener.local_addr()?.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "application listener requires a loopback address",
            ));
        }
        http::serve(
            listener,
            config,
            shutdown,
            move |request| match Timestamp::now_naive_utc() {
                Ok(now) => self.respond(request, &now),
                Err(_) => {
                    let mut response = Response::json(
                        503,
                        &crate::json::Value::String("server_clock_unavailable".into()),
                    );
                    response
                        .headers
                        .push(("Cache-Control".into(), "no-store".into()));
                    response.into()
                }
            },
        )
    }
}
